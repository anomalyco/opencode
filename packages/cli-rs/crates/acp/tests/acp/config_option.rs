use std::collections::HashMap;

use opencode_acp::catalog::{Catalog, Mode};
use opencode_acp::config_option::{Change, Selection, config_options, parse_model_selection, resolve_change};
use opencode_api::generated::{ModelInfo, ModelRef, ProviderID};
use serde_json::json;

fn model(provider: &str, id: &str, name: &str, variants: &[&str]) -> ModelInfo {
    let mut value = crate::wire::model(id, name, variants, 100_000);
    value["providerID"] = json!(provider);
    serde_json::from_value(value).expect("model")
}

fn model_ref(provider: &str, id: &str, variant: Option<&str>) -> ModelRef {
    ModelRef { id: id.to_owned(), provider_id: ProviderID(provider.to_owned()), variant: variant.map(str::to_owned) }
}

fn catalog() -> Catalog {
    Catalog {
        models: vec![
            model("anthropic", "claude/sonnet-4", "Claude Sonnet 4", &["default", "high", "very-high"]),
            model("openai", "gpt-5", "GPT-5", &["minimal", "low"]),
            model("anthropic", "claude-opus", "Claude Opus", &[]),
            model("anthropic", "claude-haiku", "Claude Haiku", &[]),
            model("test", "effort", "Effort", &["low", "default", "high"]),
        ],
        default_model: model_ref("openai", "gpt-5", None),
        modes: vec![Mode { id: "build".to_owned(), name: "Build".to_owned(), description: None }],
        default_mode_id: "build".to_owned(),
        commands: Vec::new(),
        skills: Vec::new(),
        provider_names: HashMap::from([(ProviderID("anthropic".to_owned()), "Anthropic".to_owned())]),
    }
}

// Grouped by provider ID; inside a provider, the server's order (newest first), not the names' order.
#[test]
fn labels_models_with_their_provider_display_name_or_id() {
    let model =
        config_options(&catalog(), &Selection::default()).into_iter().find(|option| option["id"] == "model").unwrap();
    assert_eq!(
        model["options"],
        json!([
            { "value": "anthropic/claude/sonnet-4", "name": "Anthropic / Claude Sonnet 4" },
            { "value": "anthropic/claude-opus", "name": "Anthropic / Claude Opus" },
            { "value": "anthropic/claude-haiku", "name": "Anthropic / Claude Haiku" },
            { "value": "openai/gpt-5", "name": "openai / GPT-5" },
            { "value": "test/effort", "name": "test / Effort" },
        ])
    );
}

fn effort_option(provider: &str, id: &str) -> Option<serde_json::Value> {
    let selection = Selection { model: Some(model_ref(provider, id, Some("missing"))), mode_id: None };
    config_options(&catalog(), &selection).into_iter().find(|option| option["id"] == "effort")
}

#[test]
fn builds_effort_option_from_variants_and_falls_back_to_default_when_current_variant_is_invalid() {
    assert_eq!(
        effort_option("test", "effort"),
        Some(json!({
            "id": "effort",
            "name": "Effort",
            "description": "Available effort levels for this model",
            "category": "thought_level",
            "type": "select",
            "currentValue": "default",
            "options": [
                { "value": "low", "name": "Low" },
                { "value": "default", "name": "Default" },
                { "value": "high", "name": "High" },
            ],
        }))
    );
    assert_eq!(effort_option("openai", "gpt-5").unwrap()["currentValue"], "minimal");
}

#[test]
fn parses_the_model_selection_preferring_exact_slash_containing_model_ids() {
    let rows = [
        ("openai/gpt-5", model_ref("openai", "gpt-5", None)),
        ("openai/gpt-5/low", model_ref("openai", "gpt-5", Some("low"))),
        ("anthropic/claude/sonnet-4", model_ref("anthropic", "claude/sonnet-4", None)),
        ("anthropic/claude/sonnet-4/high", model_ref("anthropic", "claude/sonnet-4", Some("high"))),
        ("anthropic/claude/sonnet-4/missing", model_ref("anthropic", "claude/sonnet-4/missing", None)),
    ];
    let models = catalog().models;
    for (value, expected) in rows {
        assert_eq!(parse_model_selection(value, &models), expected, "{value}");
    }
}

#[test]
fn uses_configured_default_effort_and_omits_synthetic_default_option() {
    let mut configured_settings = crate::wire::model("kimi", "Kimi", &["low", "high", "max"], 100_000);
    configured_settings["providerID"] = json!("nvidia");
    configured_settings["settings"] = json!({ "reasoningEffort": "max" });

    let mut configured_exp = crate::wire::model("glm", "GLM", &["low", "high", "max"], 100_000);
    configured_exp["providerID"] = json!("nvidia");
    configured_exp["experimental"] = json!({ "defaultVariant": "high" });

    let mut cat = catalog();
    cat.models.push(serde_json::from_value(configured_settings).expect("kimi"));
    cat.models.push(serde_json::from_value(configured_exp).expect("glm"));

    let kimi_unset = Selection { model: Some(model_ref("nvidia", "kimi", None)), mode_id: None };
    let kimi_effort = config_options(&cat, &kimi_unset).into_iter().find(|option| option["id"] == "effort").unwrap();
    assert_eq!(kimi_effort["currentValue"], json!("max"));
    assert_eq!(
        kimi_effort["options"],
        json!([
            { "value": "low", "name": "Low" },
            { "value": "high", "name": "High" },
            { "value": "max", "name": "Max" },
        ])
    );

    let glm_unset = Selection { model: Some(model_ref("nvidia", "glm", None)), mode_id: None };
    let glm_effort = config_options(&cat, &glm_unset).into_iter().find(|option| option["id"] == "effort").unwrap();
    assert_eq!(glm_effort["currentValue"], json!("high"));
    assert_eq!(
        glm_effort["options"],
        json!([
            { "value": "low", "name": "Low" },
            { "value": "high", "name": "High" },
            { "value": "max", "name": "Max" },
        ])
    );

    // Explicit user choice is preserved without re-forcing the configured default.
    let glm_low = Selection { model: Some(model_ref("nvidia", "glm", Some("low"))), mode_id: None };
    let glm_low_effort = config_options(&cat, &glm_low).into_iter().find(|option| option["id"] == "effort").unwrap();
    assert_eq!(glm_low_effort["currentValue"], json!("low"));

    // Switching models resolves to the target model's configured default variant when no suffix is passed.
    let switched = resolve_change(&cat, &kimi_unset, "model", "nvidia/glm").unwrap();
    assert_eq!(switched, Change::Model(model_ref("nvidia", "glm", Some("high"))));
}
