//! Experimental APIs that may change without compatibility guarantees.
//!
//! Mirrors `@opencode/ai/experimental`. Run extraction requests with [`crate::Client::extract`]
//! or [`crate::ai::extract`], and negotiate realtime voice sessions with
//! [`crate::Client::realtime_connect`] or [`crate::ai::realtime_connect`].

pub use crate::media::extraction::{
    ExtractionAnswer, ExtractionEstimateAnswer, ExtractionField, ExtractionForecastAnswer,
    ExtractionListAnswer, ExtractionListItem, ExtractionRequest, ExtractionResponse,
    ExtractionValueAnswer, NumberOrDate, Span,
};
pub use crate::media::realtime::{
    REALTIME_ENGINES, RealtimeAuth, RealtimeConnectCall, RealtimeConnectInput, RealtimeEngine,
    RealtimeTransport, RealtimeTransportInput, RealtimeTransportType,
};
pub use crate::protocols::cloudflare_run_extraction::{
    CloudflareExtractionSettings, cloudflare_workers_ai_extraction_model,
};
