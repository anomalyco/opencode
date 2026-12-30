use opencode_api::generated::{ModelInfo, ModelRef, ProviderID};
use opencode_util::json_object;
use serde_json::{Value, json};

use crate::catalog::{BUILTIN_COMMANDS, Catalog, find_model};
use crate::error::Failure;

const DEFAULT_VARIANT: &str = "default";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Selection {
    pub model: Option<ModelRef>,
    pub mode_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Model(ModelRef),
    Mode(String),
}

impl Selection {
    pub fn apply(&self, change: &Change) -> Self {
        match change {
            Change::Model(model) => Self { model: Some(model.clone()), ..self.clone() },
            Change::Mode(mode) => Self { mode_id: Some(mode.clone()), ..self.clone() },
        }
    }
}

pub fn current_model(catalog: &Catalog, selection: &Selection) -> ModelRef {
    selection.model.clone().unwrap_or_else(|| catalog.default_model.clone())
}

pub fn configured_default_variant(model: &ModelInfo) -> Option<&str> {
    let candidate = model
        .experimental
        .as_ref()
        .and_then(|experimental| experimental.default_variant.as_deref())
        .or_else(|| {
            model.settings.as_ref().and_then(|settings| settings.extra.get("reasoningEffort")).and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|variant| !variant.is_empty() && *variant != DEFAULT_VARIANT);
    candidate.filter(|variant| model.variants.iter().any(|item| item.id == *variant))
}

pub fn config_options(catalog: &Catalog, selection: &Selection) -> Vec<Value> {
    let model = current_model(catalog, selection);
    let model_info = find_model(&catalog.models, &model);
    let variants: Vec<String> =
        model_info.map(|item| item.variants.iter().map(|variant| variant.id.clone()).collect()).unwrap_or_default();
    let configured_default = model_info.and_then(configured_default_variant);
    // Grouped by provider; inside a provider the server's order, newest first (deviation C11-acp-model-order).
    let mut models: Vec<&ModelInfo> = catalog.models.iter().collect();
    models.sort_by(|a, b| a.provider_id.0.cmp(&b.provider_id.0));
    let mut options = vec![json!({
        "id": "model",
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": advertised(&model.provider_id.0, &model.id),
        "options": models
            .iter()
            .map(|item| json!({
                "value": advertised(&item.provider_id.0, &item.id),
                "name": format!(
                    "{} / {}",
                    catalog.provider_names.get(&item.provider_id).map_or(item.provider_id.0.as_str(), String::as_str),
                    item.name,
                ),
            }))
            .collect::<Vec<_>>(),
    })];
    if !variants.is_empty() {
        let mut values: Vec<String> = Vec::new();
        for variant in &variants {
            if !values.contains(variant) {
                values.push(variant.clone());
            }
        }
        if configured_default.is_none() && !values.iter().any(|variant| variant == DEFAULT_VARIANT) {
            values.push(DEFAULT_VARIANT.to_owned());
        }
        options.push(json!({
            "id": "effort",
            "name": "Effort",
            "description": "Available effort levels for this model",
            "category": "thought_level",
            "type": "select",
            "currentValue": select_variant(model.variant.as_deref(), &variants, configured_default),
            "options": values
                .iter()
                .map(|value| json!({ "value": value, "name": title_case(value) }))
                .collect::<Vec<_>>(),
        }));
    }
    options.push(json!({
        "id": "mode",
        "name": "Session Mode",
        "category": "mode",
        "type": "select",
        "currentValue": selection.mode_id.clone().unwrap_or_else(|| catalog.default_mode_id.clone()),
        "options": catalog
            .modes
            .iter()
            .map(|mode| {
                let description = mode.description.as_ref().filter(|text| !text.is_empty());
                json_object! { "value": mode.id, "name": mode.name, "description"?: description }
            })
            .collect::<Vec<_>>(),
    }));
    options
}

pub fn current_mode<'a>(catalog: &'a Catalog, selection: &'a Selection) -> &'a str {
    selection.mode_id.as_deref().unwrap_or(&catalog.default_mode_id)
}

/// The legacy ACP modes view of the `mode` config option, kept in sync with it.
pub fn mode_state(catalog: &Catalog, selection: &Selection) -> Value {
    json!({
        "currentModeId": current_mode(catalog, selection),
        "availableModes": catalog
            .modes
            .iter()
            .map(|mode| {
                let description = mode.description.as_ref().filter(|text| !text.is_empty());
                json_object! { "id": mode.id, "name": mode.name, "description"?: description }
            })
            .collect::<Vec<_>>(),
    })
}

pub fn available_commands(catalog: &Catalog) -> Vec<Value> {
    catalog
        .commands
        .iter()
        .map(|command| {
            json!({
                "name": command.name,
                "description": command.description.clone().unwrap_or_default(),
            })
        })
        .chain(
            BUILTIN_COMMANDS.iter().map(|(name, description, _)| json!({ "name": name, "description": description })),
        )
        .chain(catalog.skills.iter().map(|skill| {
            json!({
                "name": skill.id.0,
                "description": skill.description.clone().unwrap_or_default(),
            })
        }))
        .collect()
}

pub fn resolve_change(
    catalog: &Catalog,
    selection: &Selection,
    config_id: &str,
    value: &str,
) -> Result<Change, Failure> {
    let current = current_model(catalog, selection);
    match config_id {
        "model" => require_model(catalog, value, &current).map(Change::Model),
        "effort" => {
            let model = find_model(&catalog.models, &current);
            let known = model.is_some_and(|model| {
                value == DEFAULT_VARIANT || model.variants.iter().any(|variant| variant.id == value)
            });
            if !known {
                return Err(Failure::InvalidEffort { effort: value.to_owned() });
            }
            let resolved = if value == DEFAULT_VARIANT {
                model.and_then(configured_default_variant).unwrap_or(DEFAULT_VARIANT)
            } else {
                value
            };
            Ok(Change::Model(ModelRef { variant: Some(resolved.to_owned()), ..current }))
        }
        "mode" => catalog
            .modes
            .iter()
            .find(|mode| mode.id == value)
            .map(|mode| Change::Mode(mode.id.clone()))
            .ok_or_else(|| Failure::InvalidMode { mode: value.to_owned() }),
        _ => Err(Failure::InvalidConfigOption { config_id: config_id.to_owned() }),
    }
}

pub fn parse_model_selection(value: &str, models: &[ModelInfo]) -> ModelRef {
    let reference = |model: &ModelInfo, variant: Option<String>| ModelRef {
        id: model.id.clone(),
        provider_id: model.provider_id.clone(),
        variant,
    };
    if let Some(exact) = models.iter().find(|model| advertised(&model.provider_id.0, &model.id) == value) {
        return reference(exact, None);
    }
    let separator = value.rfind('/');
    let variant = separator.map_or(value, |index| &value[index + 1..]);
    let base_value = separator.map_or("", |index| &value[..index]);
    // JS `slice(0, -1)` when there is no slash.
    let base_value =
        if separator.is_none() { value.get(..value.len().saturating_sub(1)).unwrap_or_default() } else { base_value };
    if let Some(base) = models.iter().find(|model| {
        advertised(&model.provider_id.0, &model.id) == base_value
            && model.variants.iter().any(|item| item.id == variant)
    }) {
        return reference(base, Some(variant.to_owned()));
    }
    match value.find('/') {
        None => ModelRef { id: String::new(), provider_id: ProviderID(value.to_owned()), variant: None },
        Some(index) => ModelRef {
            id: value[index + 1..].to_owned(),
            provider_id: ProviderID(value[..index].to_owned()),
            variant: None,
        },
    }
}

fn require_model(catalog: &Catalog, value: &str, current: &ModelRef) -> Result<ModelRef, Failure> {
    let selected = parse_model_selection(value, &catalog.models);
    let Some(model) = find_model(&catalog.models, &selected) else {
        return Err(Failure::InvalidModel { model_id: value.to_owned(), provider_id: Some(selected.provider_id.0) });
    };
    let selected_variant = model.variants.iter().find(|variant| Some(&variant.id) == selected.variant.as_ref());
    if let Some(variant) = &selected.variant
        && selected_variant.is_none()
    {
        return Err(Failure::InvalidEffort { effort: variant.clone() });
    }
    let same = current.provider_id == model.provider_id && current.id == model.id;
    let keeps = current
        .variant
        .as_deref()
        .is_some_and(|variant| variant == DEFAULT_VARIANT || model.variants.iter().any(|item| item.id == variant));
    let variant = selected_variant
        .map(|variant| variant.id.clone())
        .or_else(|| (same && keeps).then(|| current.variant.clone()).flatten())
        .or_else(|| configured_default_variant(model).map(str::to_owned));
    Ok(ModelRef { id: model.id.clone(), provider_id: model.provider_id.clone(), variant })
}

fn advertised(provider_id: &str, id: &str) -> String {
    format!("{provider_id}/{id}")
}

fn select_variant(variant: Option<&str>, variants: &[String], configured_default: Option<&str>) -> String {
    let Some(variant) = variant.filter(|variant| !variant.is_empty() && *variant != DEFAULT_VARIANT) else {
        return configured_default.unwrap_or(DEFAULT_VARIANT).to_owned();
    };
    if variants.iter().any(|item| item == variant) {
        return variant.to_owned();
    }
    if let Some(default) = configured_default {
        return default.to_owned();
    }
    if variants.iter().any(|item| item == DEFAULT_VARIANT) {
        return DEFAULT_VARIANT.to_owned();
    }
    variants.first().cloned().unwrap_or_else(|| DEFAULT_VARIANT.to_owned())
}

fn title_case(value: &str) -> String {
    value
        .split(['_', '-'])
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
