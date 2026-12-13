//! Cloudflare Workers AI / AI Gateway Run API Decisions wire protocol (`POST /ai/run`).
//!
//! Port of `packages/ai/src/protocols/cloudflare-run-decisions.ts`.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::api::{Api, DecisionProtocol};
use crate::error::{AiError, Result};
use crate::media::decision::{DecisionRequest, DecisionResponse};
use crate::protocols::system_one::{self, SystemOneMediaInput};

const ID: &str = "cloudflare-run-decisions";
const NAME: &str = "Cloudflare Run";

/// Cloudflare Run API decisions protocol implementation.
pub struct CloudflareRunDecisionsProtocol;

/// Construct the canonical `cloudflare-run-decisions` [`Api`] handle.
pub fn api() -> Api {
    Api::decision(ID, Arc::new(CloudflareRunDecisionsProtocol))
}

#[derive(Debug, Deserialize)]
struct Envelope {
    result: EnvelopeResult,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum EnvelopeResult {
    Direct(system_one::WireResponse),
    Completed {
        state: CompletedTag,
        result: system_one::WireResponse,
    },
}

#[derive(Debug, Deserialize)]
enum CompletedTag {
    #[serde(rename = "Completed")]
    Completed,
}

impl DecisionProtocol for CloudflareRunDecisionsProtocol {
    fn id(&self) -> &'static str {
        ID
    }

    fn path(&self, _model_id: &str) -> String {
        String::new()
    }

    fn inline_media(&self) -> bool {
        true
    }

    fn encode_request(&self, request: &DecisionRequest) -> Result<Map<String, Value>> {
        let input = system_one::encode_body(request, SystemOneMediaInput::Root)?;
        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("input".into(), Value::Object(input));
        Ok(body)
    }

    fn decode_response(&self, request: &DecisionRequest, body: &str) -> Result<DecisionResponse> {
        let envelope: Envelope = serde_json::from_str(body).map_err(|err| {
            AiError::invalid_output(
                ID,
                format!("{NAME} returned an invalid response: {err}"),
                Some(body.to_owned()),
            )
        })?;
        let inner = match envelope.result {
            EnvelopeResult::Direct(res)
            | EnvelopeResult::Completed {
                state: CompletedTag::Completed,
                result: res,
            } => res,
        };
        system_one::to_response(inner, request, request.model.metadata_key(), ID, body)
    }
}
