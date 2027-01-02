//! Experimental Cloudflare Workers AI Run API Extraction wire protocol (`POST /ai/run/{model}`).
//!
//! Port of `packages/ai/src/experimental/cloudflare-run-extraction.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::api::{Api, ExtractionProtocol};
use crate::error::{AiError, AiErrorReason, Result};
use crate::media::extraction::{
    ExtractionAnswer, ExtractionEstimateAnswer, ExtractionForecastAnswer, ExtractionListAnswer,
    ExtractionRequest, ExtractionResponse, ExtractionValueAnswer,
};
use crate::protocols::shared::{merge_json_records, total_tokens};
use crate::provider::{AuthSource, Model, Provider};
use crate::schema::events::Usage;
use crate::secret::Secret;

const ID: &str = "cloudflare-run-extraction";
const NAME: &str = "Cloudflare Run";
const PROVIDER_ID: &str = "cloudflare-workers-ai";

/// Environment variables Cloudflare Workers AI reads its key from.
pub const WORKERS_AI_AUTH_ENV_VARS: &[&str] = &[
    "CLOUDFLARE_API_KEY",
    "CLOUDFLARE_WORKERS_AI_TOKEN",
    "CLOUDFLARE_API_TOKEN",
];

/// Cloudflare Run API extraction protocol implementation (Clairic).
pub struct CloudflareRunExtractionProtocol;

/// Construct the canonical `cloudflare-run-extraction` [`Api`] handle.
pub fn api() -> Api {
    Api::extraction(ID, Arc::new(CloudflareRunExtractionProtocol))
}

#[derive(Debug, Deserialize)]
struct Envelope {
    result: ExtractionResult,
}

#[derive(Debug, Deserialize)]
struct ExtractionResult {
    model: String,
    answers: Map<String, Value>,
    truncated: Option<bool>,
    state_text: Option<String>,
    usage: Option<Map<String, Value>>,
}

impl ExtractionProtocol for CloudflareRunExtractionProtocol {
    fn path(&self, model_id: &str) -> String {
        format!("/{model_id}")
    }

    fn encode_request(&self, request: &ExtractionRequest) -> Result<Map<String, Value>> {
        let mut fields = Map::new();
        for (name, field) in &request.fields {
            let mut obj = Map::new();
            obj.insert("type".into(), Value::String(field.field_type.clone()));
            if let Some(instructions) = &field.instructions {
                obj.insert("instructions".into(), Value::String(instructions.clone()));
            }
            if let Some(threshold) = field.null_threshold {
                obj.insert("null_threshold".into(), Value::from(threshold));
            }
            for (k, v) in &field.extra {
                obj.insert(k.clone(), v.clone());
            }
            fields.insert(name.clone(), Value::Object(obj));
        }

        let mut body = merge_json_records(&request.native_raw, request.http.body_object()?);
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("state".into(), Value::String(request.input.clone()));
        body.insert("fields".into(), Value::Object(fields));
        if let Some(reference_date) = &request.reference_date {
            body.insert(
                "reference_date".into(),
                Value::String(reference_date.clone()),
            );
        }
        Ok(body)
    }

    fn decode_response(
        &self,
        request: &ExtractionRequest,
        body: &str,
    ) -> Result<ExtractionResponse> {
        let envelope: Envelope = serde_json::from_str(body).map_err(|err| {
            AiError::invalid_output(
                ID,
                format!("{NAME} returned an invalid response: {err}"),
                Some(body.to_owned()),
            )
        })?;
        let mut result = envelope.result;

        let mut answers = BTreeMap::new();
        for (name, field) in &request.fields {
            let Some(raw) = result.answers.remove(name) else {
                return Err(AiError::invalid_output(
                    ID,
                    format!("{NAME} returned no answer for {name}"),
                    Some(body.to_owned()),
                ));
            };
            let Value::Object(raw_obj) = raw else {
                return Err(AiError::invalid_output(
                    ID,
                    format!("{NAME} returned an invalid answer for {name}"),
                    Some(body.to_owned()),
                ));
            };
            let decoded = decode_field_answer(name, &field.field_type, raw_obj, body)?;
            answers.insert(name.clone(), decoded);
        }

        let usage = result.usage.map(|raw_usage| {
            let input_tokens = raw_usage.get("input_tokens").and_then(Value::as_u64);
            let output_tokens = raw_usage.get("output_tokens").and_then(Value::as_u64);
            let mut usage_native = BTreeMap::new();
            usage_native.insert(PROVIDER_ID.to_owned(), raw_usage);
            Usage {
                input_tokens,
                output_tokens,
                total_tokens: total_tokens(input_tokens, output_tokens, None),
                native: Some(usage_native),
                ..Default::default()
            }
        });

        let mut provider_meta = Map::new();
        provider_meta.insert("model".into(), Value::String(result.model));
        if let Some(truncated) = result.truncated {
            provider_meta.insert("truncated".into(), Value::Bool(truncated));
        }
        if let Some(state_text) = result.state_text {
            provider_meta.insert("stateText".into(), Value::String(state_text));
        }
        let mut native = BTreeMap::new();
        native.insert(PROVIDER_ID.to_owned(), provider_meta);

        Ok(ExtractionResponse {
            answers,
            usage,
            native: Some(native),
        })
    }
}

fn decode_field_answer(
    name: &str,
    field_type: &str,
    raw_obj: Map<String, Value>,
    body: &str,
) -> Result<ExtractionAnswer> {
    let invalid = |detail: &dyn std::fmt::Display| {
        AiError::invalid_output(
            ID,
            format!("{NAME} returned an invalid answer for {name}: {detail}"),
            Some(body.to_owned()),
        )
    };
    match field_type {
        "text" | "date" | "time" | "datetime" => {
            if !raw_obj.contains_key("value") {
                return Err(invalid(&"missing required `value` field"));
            }
            let parsed: ExtractionValueAnswer<String> =
                serde_json::from_value(Value::Object(raw_obj)).map_err(|e| invalid(&e))?;
            Ok(ExtractionAnswer::Text(parsed))
        }
        "number" | "duration" => {
            if !raw_obj.contains_key("value") {
                return Err(invalid(&"missing required `value` field"));
            }
            let parsed: ExtractionValueAnswer<f64> =
                serde_json::from_value(Value::Object(raw_obj)).map_err(|e| invalid(&e))?;
            Ok(ExtractionAnswer::Number(parsed))
        }
        "list" => {
            if !raw_obj.contains_key("value") {
                return Err(invalid(&"missing required `value` field"));
            }
            let parsed: ExtractionListAnswer =
                serde_json::from_value(Value::Object(raw_obj)).map_err(|e| invalid(&e))?;
            Ok(ExtractionAnswer::List(parsed))
        }
        "estimate" => {
            let parsed: ExtractionEstimateAnswer =
                serde_json::from_value(Value::Object(raw_obj)).map_err(|e| invalid(&e))?;
            Ok(ExtractionAnswer::Estimate(parsed))
        }
        "forecast" => {
            let parsed: ExtractionForecastAnswer =
                serde_json::from_value(Value::Object(raw_obj)).map_err(|e| invalid(&e))?;
            Ok(ExtractionAnswer::Forecast(parsed))
        }
        _ => Ok(ExtractionAnswer::Custom(raw_obj)),
    }
}

/// Settings for [`cloudflare_workers_ai_extraction_model`].
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct CloudflareExtractionSettings {
    /// Account ID.
    pub account_id: Option<String>,
    /// Base URL override for outbound requests.
    pub base_url: Option<String>,
    /// Per-request credential override taking precedence over provider auth.
    pub api_key: Option<Secret>,
    /// No auth.
    pub no_auth: bool,
}

impl CloudflareExtractionSettings {
    /// Account.
    pub fn account(account_id: impl Into<String>) -> Self {
        Self {
            account_id: Some(account_id.into()),
            ..Self::default()
        }
    }

    /// Base URL.
    pub fn base_url(base_url: impl Into<String>) -> Self {
        Self {
            base_url: Some(base_url.into()),
            ..Self::default()
        }
    }

    /// Set API key.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Set no auth.
    pub fn no_auth(mut self) -> Self {
        self.no_auth = true;
        self
    }
}

/// Derive Cloudflare's `/ai/run` base URL from either `account_id` or a `base_url` ending in `/ai/v1`.
pub(crate) fn cloudflare_run_base_url(
    account_id: Option<&str>,
    base_url: Option<&str>,
    provider_id: &str,
    name: &str,
) -> Result<String> {
    let ai_v1 = match (base_url.filter(|s| !s.is_empty()), account_id) {
        (Some(url), _) => url.trim_end_matches('/').to_owned(),
        (None, Some(account)) if !account.trim().is_empty() => format!(
            "https://api.cloudflare.com/client/v4/accounts/{}/ai/v1",
            url::form_urlencoded::byte_serialize(account.as_bytes()).collect::<String>()
        ),
        (None, _) => {
            return Err(AiError::new(
                AiErrorReason::ProviderConfiguration {
                    provider: provider_id.into(),
                },
                format!("{name}.configure requires accountId unless baseURL is supplied"),
            ));
        }
    };
    let Some(prefix) = ai_v1.strip_suffix("/ai/v1") else {
        return Err(AiError::new(
            AiErrorReason::ProviderConfiguration {
                provider: provider_id.into(),
            },
            format!(
                "{name} needs accountId or a baseURL ending in /ai/v1 to derive the Run API base"
            ),
        ));
    };
    Ok(format!("{prefix}/ai/run"))
}

/// Experimental: build a Clairic extraction [`Model`] on Cloudflare Workers AI's Run API.
pub fn cloudflare_workers_ai_extraction_model(
    model_id: impl Into<crate::schema::ids::ModelId>,
    settings: CloudflareExtractionSettings,
) -> Result<Model> {
    let run_base = cloudflare_run_base_url(
        settings.account_id.as_deref(),
        settings.base_url.as_deref(),
        PROVIDER_ID,
        "CloudflareWorkersAI",
    )?;
    let auth = if settings.no_auth {
        AuthSource::None
    } else if let Some(key) = settings.api_key {
        AuthSource::bearer(key)
    } else {
        AuthSource::bearer_env(WORKERS_AI_AUTH_ENV_VARS.iter().copied())
    };
    let provider = Provider::builder(PROVIDER_ID)
        .base_url(run_base)
        .auth(auth)
        .api(api())
        .build()?;
    provider.model_for_kind(
        crate::api::ApiKind::Extraction,
        model_id,
        Default::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_base_url_falls_back_to_account_id() {
        assert_eq!(
            cloudflare_run_base_url(Some("acct-1"), Some(""), PROVIDER_ID, "CloudflareWorkersAI",)
                .unwrap(),
            "https://api.cloudflare.com/client/v4/accounts/acct-1/ai/run"
        );
    }
}
