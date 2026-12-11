//! Experimental APIs that may change without compatibility guarantees.
//!
//! Mirrors `@opencode/ai/experimental`. Enabled via the opt-in `experimental` Cargo feature.

use crate::client::{Client, RunOptions};
use crate::error::Result;

pub use crate::media::extraction::{
    ExtractionAnswer, ExtractionEstimateAnswer, ExtractionField, ExtractionForecastAnswer,
    ExtractionListAnswer, ExtractionListItem, ExtractionRequest, ExtractionResponse,
    ExtractionValueAnswer, NumberOrDate, Span,
};
pub use crate::protocols::cloudflare_run_extraction::{
    CloudflareExtractionSettings, cloudflare_workers_ai_extraction_model,
};

/// Experimental: extract typed fields from text using `client`.
pub async fn generate(client: &Client, request: ExtractionRequest) -> Result<ExtractionResponse> {
    generate_with(client, request, RunOptions::default()).await
}

/// Experimental: run [`generate`] with per-call [`RunOptions`].
pub async fn generate_with(
    client: &Client,
    request: ExtractionRequest,
    options: RunOptions,
) -> Result<ExtractionResponse> {
    crate::media::extraction::execute_extraction(client.executor()?, request, options).await
}
