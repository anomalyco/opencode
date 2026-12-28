//! Baseten inference provider ([`Baseten`]).
//!
//! Port of `packages/ai/src/providers/baseten.ts`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::protocols::{openai_chat, system_one};
use crate::provider::{AuthSource, Provider};
use crate::schema::options::NativeOptions;

pub(crate) const DEFAULT_BASE_URL: &str = "https://inference.baseten.co/v1";

/// Typed options for Baseten System One decision requests. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BasetenDecisionOptions {
    /// Max len.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_len: Option<u64>,
}

impl From<BasetenDecisionOptions> for NativeOptions {
    fn from(opts: BasetenDecisionOptions) -> Self {
        match serde_json::to_value(opts) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

define_provider_handle! {
    /// Typed Baseten provider handle serving Chat Completions and System One decisions.
    pub struct Baseten;
}
impl_provider_default_from_env!(Baseten);
impl_provider_language!(Baseten);
impl_provider_decision!(Baseten);

impl Baseten {
    /// Build the Baseten provider reading `BASETEN_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        let pb = Provider::builder("baseten")
            .base_url(DEFAULT_BASE_URL)
            .auth(AuthSource::bearer_env(["BASETEN_API_KEY"]))
            .api(openai_chat::api())
            .api(system_one::baseten_api());
        #[cfg(feature = "catalog")]
        let pb = pb.catalog(crate::catalog::baseten().clone());
        Self::from_provider(pb.build_builtin())
    }
}
