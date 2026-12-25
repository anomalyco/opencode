//! Bundled models.dev catalog conformance and cross-language drift tests.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use opencode_ai::providers::{anthropic, openai, opencode};
use opencode_ai::{ModelDefinition, ModelLimits, Provider, ToolUpdateKind};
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

    let providers: [(&str, Provider); 3] = [
        (
            "anthropic",
            anthropic::Anthropic::from_env()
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
        let path = rs_dir.join(format!("{name}.json"));
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let doc: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()));
        let apis = doc
            .as_object()
            .unwrap_or_else(|| panic!("expected top-level object in {}", path.display()));
        for api in apis.keys() {
            if provider
                .try_model_with("catalog-api-probe", ModelDefinition::api(api))
                .is_err()
            {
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
