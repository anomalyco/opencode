//! Bundled models.dev catalog conformance and cross-language drift tests.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use opencode_ai::Provider;
use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::{
    alibaba, amazon_bedrock, anthropic, azure, baseten, byteplus, cerebras, cloudflare_ai_gateway,
    cloudflare_workers_ai, cohere, deepinfra, deepseek, digitalocean, elevenlabs, fireworks,
    google, google_vertex, groq, meta, minimax, mistral, moonshot, openai, opencode, openrouter,
    togetherai, typesafe_ai, venice, vercel_ai_gateway, volcengine, xai, zai, zai_coding_plan,
};
use opencode_ai::schema::options::{ModelLimits, ToolUpdateKind};
use regex::Regex;
use serde_json::Value;

/// Bundled catalog APIs not yet registered on their Rust provider (currently falling back
/// to the provider's default language API). Remove an entry once the API is registered.
const KNOWN_MISSING_CATALOG_APIS: &[(&str, &str)] = &[];

fn list_json_files(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("failed to read directory {}: {e}", dir.display()))
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("json") {
                Some(path.file_name()?.to_str()?.to_owned())
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn bundled_catalogs_match_ts_catalogs_byte_for_byte() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let rs_dir = manifest_dir.join("../opencode-ai/catalog");
    let ts_dir = manifest_dir.join("../../../ai/src/providers/catalog");

    let ts_files = list_json_files(&ts_dir);
    let rs_files = list_json_files(&rs_dir);
    assert!(
        !ts_files.is_empty(),
        "expected at least one TS catalog JSON in {}",
        ts_dir.display()
    );
    assert_eq!(
        rs_files, ts_files,
        "Catalog file set mismatch between Rust and TS — run `bun run --cwd packages/ai catalog`"
    );

    for file in &ts_files {
        let rs_path = rs_dir.join(file);
        let ts_path = ts_dir.join(file);
        let rs_bytes = std::fs::read(&rs_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", rs_path.display()));
        let ts_bytes = std::fs::read(&ts_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", ts_path.display()));
        assert_eq!(
            rs_bytes, ts_bytes,
            "Catalog drift for {file} — run `bun run --cwd packages/ai catalog`"
        );
    }
}

#[test]
fn provider_inventory_matches_ts_providers() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let ts_path = manifest_dir.join("../../../ai/src/providers.ts");
    let rs_path = manifest_dir.join("../opencode-ai/src/providers/mod.rs");

    let ts_src = std::fs::read_to_string(&ts_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", ts_path.display()));
    let rs_src = std::fs::read_to_string(&rs_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", rs_path.display()));

    let ts_re = Regex::new(
        r#"(?m)^\s*export\s+(?:\*|\{[^}]*\})\s+from\s+["']\./providers/([a-z0-9-]+)\.js["']"#,
    )
    .expect("valid TS regex");
    let rs_re = Regex::new(r"(?m)^\s*pub\s+mod\s+([a-z0-9_]+);").expect("valid Rust regex");

    let ts_providers: BTreeSet<String> = ts_re
        .captures_iter(&ts_src)
        .map(|cap| cap[1].to_owned())
        .collect();
    let rs_providers: BTreeSet<String> = rs_re
        .captures_iter(&rs_src)
        .map(|cap| cap[1].replace('_', "-"))
        .collect();

    assert!(
        !ts_providers.is_empty(),
        "expected provider exports in {}",
        ts_path.display()
    );

    let missing_in_rust: Vec<_> = ts_providers.difference(&rs_providers).collect();
    let extra_in_rust: Vec<_> = rs_providers.difference(&ts_providers).collect();
    assert!(
        missing_in_rust.is_empty() && extra_in_rust.is_empty(),
        "Provider inventory mismatch between packages/ai/src/providers.ts and packages/ai-rs/crates/opencode-ai/src/providers/mod.rs:\n  missing in Rust: {missing_in_rust:?}\n  extra in Rust: {extra_in_rust:?}"
    );
}

#[test]
fn bundled_catalog_apis_are_registered_on_rust_providers() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let rs_dir = manifest_dir.join("../opencode-ai/catalog");

    let providers: [(&str, Provider); 33] = [
        (
            "alibaba",
            alibaba::Alibaba::region("ap-southeast-1")
                .unwrap()
                .api_key("test")
                .into_provider(),
        ),
        (
            "amazon-bedrock",
            amazon_bedrock::AmazonBedrock::builder()
                .region("us-east-1")
                .api_key("test")
                .build()
                .unwrap()
                .into_provider(),
        ),
        (
            "anthropic",
            anthropic::Anthropic::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "azure",
            azure::Azure::resource("test")
                .api_key("test")
                .build()
                .unwrap()
                .into_provider(),
        ),
        (
            "baseten",
            baseten::Baseten::from_env().api_key("test").into_provider(),
        ),
        (
            "byteplus",
            byteplus::BytePlus::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "cerebras",
            cerebras::Cerebras::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "cloudflare-ai-gateway",
            cloudflare_ai_gateway::CloudflareAiGateway::account("test")
                .build()
                .api_key("test")
                .into_provider(),
        ),
        (
            "cloudflare-workers-ai",
            cloudflare_workers_ai::CloudflareWorkersAi::account("test")
                .build()
                .api_key("test")
                .into_provider(),
        ),
        (
            "cohere",
            cohere::Cohere::from_env().api_key("test").into_provider(),
        ),
        (
            "deepinfra",
            deepinfra::DeepInfra::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "deepseek",
            deepseek::DeepSeek::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "digitalocean",
            digitalocean::DigitalOcean::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "elevenlabs",
            elevenlabs::ElevenLabs::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "fireworks",
            fireworks::Fireworks::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "google",
            google::Google::from_env().api_key("test").into_provider(),
        ),
        (
            "google-vertex",
            google_vertex::GoogleVertex::builder()
                .project("test")
                .location("global")
                .access_token("test")
                .build()
                .into_provider(),
        ),
        (
            "groq",
            groq::Groq::from_env().api_key("test").into_provider(),
        ),
        (
            "meta",
            meta::Meta::from_env().api_key("test").into_provider(),
        ),
        (
            "minimax",
            minimax::MiniMax::from_env().api_key("test").into_provider(),
        ),
        (
            "mistral",
            mistral::Mistral::from_env().api_key("test").into_provider(),
        ),
        (
            "moonshot",
            moonshot::Moonshot::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "openai",
            openai::OpenAi::from_env().api_key("test").into_provider(),
        ),
        (
            "opencode",
            opencode::OpenCode::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "openrouter",
            openrouter::OpenRouter::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "togetherai",
            togetherai::TogetherAi::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "typesafe-ai",
            typesafe_ai::TypesafeAi::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "venice",
            venice::Venice::from_env().api_key("test").into_provider(),
        ),
        (
            "vercel-ai-gateway",
            vercel_ai_gateway::VercelAiGateway::from_env()
                .api_key("test")
                .into_provider(),
        ),
        (
            "volcengine",
            volcengine::Volcengine::from_env()
                .api_key("test")
                .into_provider(),
        ),
        ("xai", xai::Xai::from_env().api_key("test").into_provider()),
        ("zai", zai::Zai::from_env().api_key("test").into_provider()),
        (
            "zai-coding-plan",
            zai_coding_plan::ZaiCodingPlan::from_env()
                .api_key("test")
                .into_provider(),
        ),
    ];

    let checked_files: BTreeSet<String> = providers
        .iter()
        .map(|(name, _)| format!("{name}.json"))
        .collect();
    let actual_files = list_json_files(&rs_dir);
    assert_eq!(
        checked_files, actual_files,
        "Update bundled_catalog_apis_are_registered_on_rust_providers to cover every catalog JSON"
    );

    let mut missing = BTreeSet::new();
    for (name, provider) in &providers {
        assert!(
            !provider.models().is_empty(),
            "expected bundled catalog to be attached to Rust provider {name}"
        );
        let path = rs_dir.join(format!("{name}.json"));
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let doc: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()));
        let apis = doc
            .as_object()
            .unwrap_or_else(|| panic!("expected top-level object in {}", path.display()));
        for api in apis.keys() {
            let def = || ModelDefinition::api(api);
            let registered = provider.try_model_with("catalog-api-probe", def()).is_ok()
                || provider.try_image_with("catalog-api-probe", def()).is_ok()
                || provider.try_video_with("catalog-api-probe", def()).is_ok()
                || provider.try_speech_with("catalog-api-probe", def()).is_ok()
                || provider
                    .try_transcription_with("catalog-api-probe", def())
                    .is_ok()
                || provider
                    .try_embedding_with("catalog-api-probe", def())
                    .is_ok()
                || provider
                    .try_decision_with("catalog-api-probe", def())
                    .is_ok();
            if !registered {
                missing.insert(((*name).to_owned(), api.clone()));
            }
        }
    }

    let known: BTreeSet<(String, String)> = KNOWN_MISSING_CATALOG_APIS
        .iter()
        .map(|(p, a)| ((*p).to_owned(), (*a).to_owned()))
        .collect();
    let unexpected: Vec<_> = missing.difference(&known).collect();
    let stale: Vec<_> = known.difference(&missing).collect();

    assert!(
        unexpected.is_empty(),
        "Bundled catalog references unregistered Rust provider APIs (models would silently fall back to the default API): {unexpected:?}"
    );
    assert!(
        stale.is_empty(),
        "Stale entries in KNOWN_MISSING_CATALOG_APIS (now registered or removed from catalog — delete them): {stale:?}"
    );
}

#[test]
fn bundled_providers_expose_expected_catalog_metadata() {
    let oa = openai::OpenAi::from_env().api_key("test");
    assert!(oa.models().len() >= 40);

    let luna = oa.model("gpt-6-luna");
    assert_eq!(luna.api().name(), "responses");
    assert!(luna.capabilities().async_tools());
    assert_eq!(
        luna.capabilities().tool_updates(),
        &[
            ToolUpdateKind::Add,
            ToolUpdateKind::Remove,
            ToolUpdateKind::Replace
        ]
    );
    assert_eq!(luna.capabilities().reasoning_updates(), Some(true));
    assert_eq!(luna.capabilities().accepts_affinity(), Some(true));
    assert_eq!(luna.limits().and_then(|l| l.context), Some(1_050_000));
    assert!(luna.cost().is_some());
    assert!(
        luna.modalities()
            .is_some_and(|m| m.input.iter().any(|x| x == "application/pdf"))
    );

    let oc = opencode::OpenCode::from_env().api_key("test");
    assert!(oc.models().len() >= 100);
    let ds = oc.model("deepseek-v4.1-flash");
    assert_eq!(ds.api().name(), "chat-completions");
    assert_eq!(
        ds.compatibility().reasoning_field.as_deref(),
        Some("reasoning_content")
    );

    let anth = anthropic::Anthropic::from_env().api_key("test");
    assert!(!anth.models().is_empty());
    let first_id = anth.models()[0];
    let claude = anth.model(first_id);
    assert_eq!(claude.api().name(), "messages");
    assert!(claude.limits().and_then(|l| l.context).is_some());
    assert!(claude.cost().is_some());
}

#[test]
fn bundled_model_uses_catalog_definition_unless_caller_defines_explicitly() {
    let provider = openai::OpenAi::from_env().api_key("test");
    assert!(provider.models().contains(&"gpt-5.4"));
    assert!(provider.models().contains(&"gpt-6-luna"));

    let bundled = provider.model("gpt-5.4-mini");
    assert_eq!(bundled.api().name(), "responses");
    assert_eq!(bundled.limits().and_then(|l| l.context), Some(400_000));
    assert_eq!(bundled.limits().and_then(|l| l.output), Some(128_000));
    assert!(
        bundled
            .capabilities()
            .effective_freeform_tools()
            .contains(&opencode_ai::schema::options::FreeformFormat::Regex)
    );

    // Explicit ModelDefinition replaces bundled catalog entry whole (matching TS opencode.test.ts).
    let named = provider
        .model_with("gpt-5.4-mini", ModelDefinition::api("responses"))
        .unwrap();
    assert!(named.limits().is_none());
    assert!(named.capabilities().tools.is_none());

    let custom_limits = provider
        .model_with(
            "gpt-5.4-mini",
            ModelDefinition::default().limits(ModelLimits {
                context: Some(200_000),
                input: None,
                output: None,
            }),
        )
        .unwrap();
    assert_eq!(custom_limits.api().name(), "responses");
    assert_eq!(
        custom_limits.limits().and_then(|l| l.context),
        Some(200_000)
    );

    let unknown = provider.model("brand-new-future-model");
    assert_eq!(unknown.api().name(), "responses");
    assert!(unknown.limits().is_none());

    // OpenCode bundled models pick their recommended API (`responses` for gpt-5-nano, `chat-completions` for deepseek).
    let oc = opencode::OpenCode::from_env().api_key("test");
    assert!(oc.models().contains(&"gpt-5-nano"));
    assert_eq!(oc.model("gpt-5-nano").api().name(), "responses");
    assert_eq!(oc.model("gpt-5-nano").metadata_key(), "openai");
    assert_eq!(
        oc.model("deepseek-v4.1-flash").api().name(),
        "chat-completions"
    );
    assert_eq!(oc.model("unknown-model").api().name(), "chat-completions");

    let mistral = oc.model("mistral-large-4");
    assert_eq!(mistral.api().name(), "mistral-chat");
    assert_eq!(mistral.metadata_key(), "mistral");
    assert_eq!(
        mistral.base_url(),
        Some("https://opencode.ai/inference/openai/v1")
    );

    let seedance = oc
        .video_with("seedance-2.0", ModelDefinition::api("seedance-video"))
        .unwrap();
    assert_eq!(seedance.api().name(), "seedance-video");
    assert_eq!(
        seedance.base_url(),
        Some("https://opencode.ai/inference/byteplus/api/v3")
    );
}

#[test]
fn bundled_non_chat_models_route_to_catalog_api() {
    let oc = opencode::OpenCode::from_env().api_key("test");

    assert_eq!(
        oc.image("gpt-image-2.5-sunburst").api().name(),
        "openai-images"
    );
    assert_eq!(
        oc.image("gemini-nano-banana-3").api().name(),
        "google-images"
    );
    assert_eq!(
        oc.image("grok-imagine-image-2.0").api().name(),
        "xai-images"
    );
    let seedream = oc.image("seedream-5.5");
    assert_eq!(seedream.api().name(), "openrouter-images");
    assert_eq!(
        seedream.base_url(),
        Some("https://opencode.ai/inference/openrouter/api/v1")
    );
    let minimax_img = oc.image("minimax-h3-image");
    assert_eq!(minimax_img.api().name(), "minimax-openai-images");
    assert_eq!(
        minimax_img.base_url(),
        Some("https://opencode.ai/inference/minimax/v1")
    );
    assert_eq!(
        oc.image_with("seedream-5.5", ModelDefinition::api("openai-images"))
            .unwrap()
            .api()
            .name(),
        "openai-images"
    );
    assert_eq!(oc.image("unknown-image").api().name(), "openai-images");

    assert_eq!(
        oc.video("gemini-omni-1.2-flash").api().name(),
        "google-interactions-video"
    );
    assert_eq!(oc.video("grok-imagine-video-1.5").api().name(), "xai-video");
    assert_eq!(oc.video("minimax-h3-video").api().name(), "minimax-video");
    let muse = oc.video("muse-video-2.0");
    assert_eq!(muse.api().name(), "meta-video");
    assert_eq!(
        muse.base_url(),
        Some("https://opencode.ai/inference/meta/v1")
    );
    let veo = oc.video("veo-3.1");
    assert_eq!(veo.api().name(), "openrouter-video");
    assert_eq!(
        veo.base_url(),
        Some("https://opencode.ai/inference/openrouter/api/v1")
    );
    assert_eq!(
        oc.video_with("veo-3.1", ModelDefinition::api("seedance-video"))
            .unwrap()
            .api()
            .name(),
        "seedance-video"
    );
    assert_eq!(
        oc.video("unknown-video").api().name(),
        "google-interactions-video"
    );

    assert_eq!(oc.decision("jev-1.14").api().name(), "system-one");
    assert_eq!(
        oc.decision("gpt-6-luna-decision").api().name(),
        "system-one"
    );
    assert_eq!(
        oc.decision_with("jev-1.14", ModelDefinition::api("openai-decisions"))
            .unwrap()
            .api()
            .name(),
        "openai-decisions"
    );
    assert_eq!(oc.speech("kokoro-82m").api().name(), "openai-speech");
    assert_eq!(
        oc.transcription("whisper-large-v3").api().name(),
        "openai-transcription"
    );
    assert_eq!(oc.embedding("bge-m3").api().name(), "openai-embeddings");
    assert_eq!(
        oc.embedding("text-embedding-3-small").api().name(),
        "openai-embeddings"
    );

    // Dynamic `Provider::try_*` accessors also consult the bundled catalog, and `model()` ignores
    // non-chat catalog entries.
    assert_eq!(
        oc.as_provider()
            .try_image("seedream-5.5")
            .unwrap()
            .api()
            .name(),
        "openrouter-images"
    );
    assert_eq!(oc.model("seedream-5.5").api().name(), "chat-completions");
    assert_eq!(
        oc.model("gemini-nano-banana-2.1").api().name(),
        "generate-content"
    );
    assert_eq!(
        oc.image("gemini-nano-banana-2.1").api().name(),
        "google-images"
    );
    assert_eq!(
        oc.model("gemini-nano-banana-3").api().name(),
        "generate-content"
    );
    assert_eq!(
        oc.models()
            .iter()
            .filter(|id| **id == "gemini-nano-banana-2.1")
            .count(),
        1
    );
    assert!(oc.models().contains(&"seedream-5.5"));
    assert!(oc.models().contains(&"veo-3.1"));

    let oa = openai::OpenAi::from_env().api_key("test");
    assert!(oa.models().contains(&"gpt-image-2"));
    assert!(oa.models().contains(&"tts-1"));
    assert!(oa.models().contains(&"whisper-1"));
    assert!(oa.models().contains(&"text-embedding-3-small"));
    assert_eq!(oa.image("gpt-image-2").api().name(), "openai-images");
    assert_eq!(oa.speech("tts-1").api().name(), "openai-speech");
    assert_eq!(
        oa.transcription("whisper-1").api().name(),
        "openai-transcription"
    );
    assert_eq!(
        oa.embedding("text-embedding-3-small").api().name(),
        "openai-embeddings"
    );
    let luna = oa.model("gpt-6-luna");
    assert_eq!(luna.api().name(), "responses");
    assert_eq!(luna.limits().and_then(|l| l.context), Some(1_050_000));
    assert_eq!(oa.decision("gpt-6-luna").api().name(), "openai-decisions");
    assert_eq!(
        oa.models().iter().filter(|id| **id == "gpt-6-luna").count(),
        1
    );
    assert_eq!(oa.model("gpt-image-2").api().name(), "responses");
}
