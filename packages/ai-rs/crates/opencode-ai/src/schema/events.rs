use std::pin::Pin;
use std::task::{Context, Poll};

use futures_core::Stream;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AiError, Result};
use crate::response::ResponseFold;
use crate::schema::finish::FinishDetails;
use crate::schema::media::MediaAsset;
use crate::schema::messages::{AssistantMessage, CompactionPart, Message};
use crate::schema::options::NativeMetadata;
use crate::schema::tools::ToolResultValue;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImageMeter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub megapixels: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioMeter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoMeter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
}

/// Input/output modality meter flow attached to [`Usage`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageFlow<T> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<T>,
}

/// Experimental provider-reported usage units (character-metered TTS, plan credits).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExperimentalUsage {
    #[serde(rename = "inputCharacters", skip_serializing_if = "Option::is_none")]
    pub input_characters: Option<u64>,
    #[serde(rename = "planCredits", skip_serializing_if = "Option::is_none")]
    pub plan_credits: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UsageCostSource {
    Provider,
    Estimate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageCost {
    pub usd: f64,
    pub source: UsageCostSource,
}

/// Token and modality usage reported by a provider.
///
/// Follows the inclusive-totals + non-overlapping-breakdown invariant:
/// `non_cached_input_tokens + cache_read_input_tokens + cache_write_input_tokens == input_tokens`
/// and `reasoning_tokens <= output_tokens`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(rename = "contextTokens", skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(rename = "inputTokens", skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(rename = "outputTokens", skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(
        rename = "nonCachedInputTokens",
        skip_serializing_if = "Option::is_none"
    )]
    pub non_cached_input_tokens: Option<u64>,
    #[serde(
        rename = "cacheReadInputTokens",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(
        rename = "cacheWriteInputTokens",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_write_input_tokens: Option<u64>,
    #[serde(rename = "reasoningTokens", skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(rename = "totalTokens", skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(rename = "webSearches", skip_serializing_if = "Option::is_none")]
    pub web_searches: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<UsageFlow<ImageMeter>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<UsageFlow<AudioMeter>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<UsageFlow<VideoMeter>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experimental: Option<ExperimentalUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<UsageCost>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl Usage {
    /// Non-reasoning output tokens: `output_tokens.saturating_sub(reasoning_tokens)`.
    pub fn visible_output_tokens(&self) -> u64 {
        self.output_tokens
            .unwrap_or(0)
            .saturating_sub(self.reasoning_tokens.unwrap_or(0))
    }

    /// Combine two optional [`Usage`] records across steps or batched requests (mirrors TS `addUsage`).
    #[cfg(feature = "embedding")]
    pub(crate) fn add(left: Option<Self>, right: Option<Self>) -> Option<Self> {
        let (Some(a), Some(b)) = (left.as_ref(), right.as_ref()) else {
            return left.or(right);
        };
        let sum_u64 = |x: Option<u64>, y: Option<u64>| match (x, y) {
            (None, None) => None,
            (l, r) => Some(l.unwrap_or(0).saturating_add(r.unwrap_or(0))),
        };
        let sum_f64 = |x: Option<f64>, y: Option<f64>| match (x, y) {
            (None, None) => None,
            (l, r) => Some(l.unwrap_or(0.0) + r.unwrap_or(0.0)),
        };
        let add_image = |x: Option<&ImageMeter>, y: Option<&ImageMeter>| match (x, y) {
            (None, None) => None,
            (Some(m), None) | (None, Some(m)) => Some(m.clone()),
            (Some(l), Some(r)) => Some(ImageMeter {
                tokens: sum_u64(l.tokens, r.tokens),
                images: sum_u64(l.images, r.images),
                megapixels: sum_f64(l.megapixels, r.megapixels),
            }),
        };
        let add_audio = |x: Option<&AudioMeter>, y: Option<&AudioMeter>| match (x, y) {
            (None, None) => None,
            (Some(m), None) | (None, Some(m)) => Some(m.clone()),
            (Some(l), Some(r)) => Some(AudioMeter {
                tokens: sum_u64(l.tokens, r.tokens),
                seconds: sum_f64(l.seconds, r.seconds),
            }),
        };
        let add_video = |x: Option<&VideoMeter>, y: Option<&VideoMeter>| match (x, y) {
            (None, None) => None,
            (Some(m), None) | (None, Some(m)) => Some(m.clone()),
            (Some(l), Some(r)) => Some(VideoMeter {
                tokens: sum_u64(l.tokens, r.tokens),
                seconds: sum_f64(l.seconds, r.seconds),
            }),
        };
        let add_image_flow =
            |x: Option<&UsageFlow<ImageMeter>>, y: Option<&UsageFlow<ImageMeter>>| match (x, y) {
                (None, None) => None,
                (Some(f), None) | (None, Some(f)) => Some(f.clone()),
                (Some(l), Some(r)) => Some(UsageFlow {
                    input: add_image(l.input.as_ref(), r.input.as_ref()),
                    output: add_image(l.output.as_ref(), r.output.as_ref()),
                }),
            };
        let add_audio_flow =
            |x: Option<&UsageFlow<AudioMeter>>, y: Option<&UsageFlow<AudioMeter>>| match (x, y) {
                (None, None) => None,
                (Some(f), None) | (None, Some(f)) => Some(f.clone()),
                (Some(l), Some(r)) => Some(UsageFlow {
                    input: add_audio(l.input.as_ref(), r.input.as_ref()),
                    output: add_audio(l.output.as_ref(), r.output.as_ref()),
                }),
            };
        let add_video_flow =
            |x: Option<&UsageFlow<VideoMeter>>, y: Option<&UsageFlow<VideoMeter>>| match (x, y) {
                (None, None) => None,
                (Some(f), None) | (None, Some(f)) => Some(f.clone()),
                (Some(l), Some(r)) => Some(UsageFlow {
                    input: add_video(l.input.as_ref(), r.input.as_ref()),
                    output: add_video(l.output.as_ref(), r.output.as_ref()),
                }),
            };
        let cost = match (&a.cost, &b.cost) {
            (Some(l), Some(r)) => Some(UsageCost {
                usd: l.usd + r.usd,
                source: if l.source == UsageCostSource::Provider
                    && r.source == UsageCostSource::Provider
                {
                    UsageCostSource::Provider
                } else {
                    UsageCostSource::Estimate
                },
            }),
            (Some(c), None) | (None, Some(c)) => Some(c.clone()),
            (None, None) => None,
        };
        Some(Self {
            context_tokens: b.context_tokens.or(a.context_tokens),
            input_tokens: sum_u64(a.input_tokens, b.input_tokens),
            output_tokens: sum_u64(a.output_tokens, b.output_tokens),
            non_cached_input_tokens: sum_u64(a.non_cached_input_tokens, b.non_cached_input_tokens),
            cache_read_input_tokens: sum_u64(a.cache_read_input_tokens, b.cache_read_input_tokens),
            cache_write_input_tokens: sum_u64(
                a.cache_write_input_tokens,
                b.cache_write_input_tokens,
            ),
            reasoning_tokens: sum_u64(a.reasoning_tokens, b.reasoning_tokens),
            total_tokens: sum_u64(a.total_tokens, b.total_tokens),
            web_searches: sum_u64(a.web_searches, b.web_searches),
            image: add_image_flow(a.image.as_ref(), b.image.as_ref()),
            audio: add_audio_flow(a.audio.as_ref(), b.audio.as_ref()),
            video: add_video_flow(a.video.as_ref(), b.video.as_ref()),
            experimental: None,
            cost,
            native: None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextStartEvent {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextDeltaEvent {
    pub id: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextEndEvent {
    pub id: String,
    /// Authoritative complete text; replaces accumulated deltas when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningStartEvent {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningDeltaEvent {
    pub id: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningEndEvent {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInputStartEvent {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(rename = "providerExecuted", skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInputDeltaEvent {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInputEndEvent {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInputErrorEvent {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub raw: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallEvent {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub input: Value,
    #[serde(rename = "providerExecuted", skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResultEvent {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub result: ToolResultValue,
    #[serde(rename = "providerExecuted", skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepStartEvent {
    pub index: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepFinishEvent {
    pub index: usize,
    #[serde(flatten)]
    pub finish: FinishDetails,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FinishEvent {
    #[serde(flatten)]
    pub finish: FinishDetails,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<AssistantMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaEvent {
    pub media: MediaAsset,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawEvent {
    pub data: Value,
}

/// Provider-neutral streaming event emitted by `ai::stream` and `ai::loop_stream`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum StreamEvent {
    Compaction(CompactionPart),
    StepStart(StepStartEvent),
    TextStart(TextStartEvent),
    TextDelta(TextDeltaEvent),
    TextEnd(TextEndEvent),
    ReasoningStart(ReasoningStartEvent),
    ReasoningDelta(ReasoningDeltaEvent),
    ReasoningEnd(ReasoningEndEvent),
    ToolInputStart(ToolInputStartEvent),
    ToolInputDelta(ToolInputDeltaEvent),
    ToolInputEnd(ToolInputEndEvent),
    ToolInputError(ToolInputErrorEvent),
    ToolCall(ToolCallEvent),
    ToolResult(ToolResultEvent),
    Media(MediaEvent),
    StepFinish(StepFinishEvent),
    Finish(FinishEvent),
    Raw(RawEvent),
}

/// The result of a single model call: assembled `message`, optional `usage`, and `finish`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextResponse {
    pub message: AssistantMessage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    pub finish: FinishDetails,
}

/// Which compaction mechanism to invoke on a model's API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CompactionMechanism {
    /// Dedicated compaction endpoint (e.g. `POST /responses/compact`).
    Endpoint,
    /// Streamed in-band compaction trigger (`compaction_trigger`).
    Trigger,
}

/// A replacement context window returned by explicit endpoint compaction (`/responses/compact`).
///
/// Replaces the whole input window; do not append to prior history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionResponse {
    pub replacement: Vec<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

/// A single encrypted checkpoint returned by trigger compaction (`compaction_trigger`).
///
/// Retained history and replacement-window construction belong to the caller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionCheckpointResponse {
    pub checkpoint: CompactionPart,
    #[serde(rename = "responseID")]
    pub response_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

/// Provider-neutral stream of [`StreamEvent`] items with convenience folding methods.
pub struct EventStream {
    inner: Pin<Box<dyn Stream<Item = Result<StreamEvent>> + Send>>,
}

impl EventStream {
    pub fn new(stream: impl Stream<Item = Result<StreamEvent>> + Send + 'static) -> Self {
        Self {
            inner: Box::pin(stream),
        }
    }

    /// Consume the stream and fold it into a [`TextResponse`].
    ///
    /// On a mid-stream failure, attaches any partial text received so far to [`AiError::partial`].
    pub async fn collect_response(mut self) -> Result<TextResponse> {
        let mut fold = ResponseFold::new();
        while let Some(item) = self.inner.next().await {
            match item {
                Ok(event) => fold.push(event),
                Err(err) => return Err(err.with_partial(fold.partial())),
            }
        }
        let partial = fold.partial();
        fold.complete().ok_or_else(|| {
            AiError::new(crate::error::AiErrorReason::Provider {
                message: "Stream ended without a terminal finish event".into(),
                body: None,
                http: None,
                code: None,
                problem: crate::error::ProviderProblem::IncompleteStream,
                retry_after_ms: None,
            })
            .with_partial(partial)
        })
    }

    /// Consume a `stream` or `loop_stream` and fold all steps and tool results into [`crate::Collected`].
    pub async fn collect_loop(self) -> Result<crate::loop_runner::Collected> {
        crate::loop_runner::collect_stream(self).await
    }
}

impl Stream for EventStream {
    type Item = Result<StreamEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}
