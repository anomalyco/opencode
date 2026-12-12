//! Bundled models.dev catalog conformance and cross-language drift tests.

use std::path::PathBuf;

use opencode_ai::providers::{anthropic, openai, opencode};
use opencode_ai::{ModelDefinition, ModelLimits, ToolUpdateKind};

#[test]
fn bundled_catalogs_match_ts_catalogs_byte_for_byte() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let rs_dir = manifest_dir.join("../opencode-ai/catalog");
    let ts_dir = manifest_dir.join("../../../ai/src/providers/catalog");

    for provider in ["anthropic", "openai", "opencode"] {
        let rs_path = rs_dir.join(format!("{provider}.json"));
        let ts_path = ts_dir.join(format!("{provider}.json"));
        let rs_bytes = std::fs::read(&rs_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", rs_path.display()));
        let ts_bytes = std::fs::read(&ts_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", ts_path.display()));
        assert_eq!(
            rs_bytes, ts_bytes,
            "Catalog drift for {provider}.json — run `bun script/sync-catalog.ts` in packages/ai-rs"
        );
    }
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
            .contains(&opencode_ai::FreeformFormat::Regex)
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
}
