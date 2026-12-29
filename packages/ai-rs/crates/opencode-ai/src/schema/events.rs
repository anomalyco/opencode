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

/// Usage meter for image modality billing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImageMeter {
    /// Tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// Generated or input image assets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<u64>,
    /// Megapixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub megapixels: Option<f64>,
}

/// Usage meter for audio modality billing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioMeter {
    /// Tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// Seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
}

/// Usage meter for video modality billing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoMeter {
    /// Tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// Seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
}

/// Input/output modality meter flow attached to [`Usage`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageFlow<T> {
    /// Input payload or arguments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<T>,
    /// Output payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<T>,
}

/// Experimental provider-reported usage units (character-metered TTS, plan credits).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExperimentalUsage {
    /// Input characters.
    #[serde(rename = "inputCharacters", skip_serializing_if = "Option::is_none")]
    pub input_characters: Option<u64>,
    /// Plan credits.
    #[serde(rename = "planCredits", skip_serializing_if = "Option::is_none")]
    pub plan_credits: Option<f64>,
}

/// Usage cost source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UsageCostSource {
    /// Provider variant.
    Provider,
    /// Estimate variant.
    Estimate,
}

/// Usage cost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageCost {
    /// Usd.
    pub usd: f64,
    /// Whether this cost was reported by the provider or estimated.
    pub source: UsageCostSource,
}

/// Token and modality usage reported by a provider.
///
/// Follows the inclusive-totals + non-overlapping-breakdown invariant:
/// `non_cached_input_tokens + cache_read_input_tokens + cache_write_input_tokens == input_tokens`
/// and `reasoning_tokens <= output_tokens`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Full prompt context size in tokens when distinct from `input_tokens`.
    #[serde(rename = "contextTokens", skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    /// Total input tokens processed.
    #[serde(rename = "inputTokens", skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// Total output tokens generated.
    #[serde(rename = "outputTokens", skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(
        rename = "nonCachedInputTokens",
        skip_serializing_if = "Option::is_none"
    )]
    /// Uncached input tokens.
    pub non_cached_input_tokens: Option<u64>,
    #[serde(
        rename = "cacheReadInputTokens",
        skip_serializing_if = "Option::is_none"
    )]
    /// Cache read input tokens.
    pub cache_read_input_tokens: Option<u64>,
    #[serde(
        rename = "cacheWriteInputTokens",
        skip_serializing_if = "Option::is_none"
    )]
    /// Cache write input tokens.
    pub cache_write_input_tokens: Option<u64>,
    /// Output tokens spent on internal reasoning.
    #[serde(rename = "reasoningTokens", skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// Total tokens (input plus output).
    #[serde(rename = "totalTokens", skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    /// Web searches.
    #[serde(rename = "webSearches", skip_serializing_if = "Option::is_none")]
    pub web_searches: Option<u64>,
    /// Image.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<UsageFlow<ImageMeter>>,
    /// Audio asset payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<UsageFlow<AudioMeter>>,
    /// Video.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<UsageFlow<VideoMeter>>,
    /// Experimental modality-specific usage meters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experimental: Option<ExperimentalUsage>,
    /// Total USD cost for this usage, when reported or estimated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<UsageCost>,
    /// Provider-native metadata returned by or replayed to the provider.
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
        match (left.as_ref(), right.as_ref()) {
            (Some(_), Some(_)) => crate::agent_loop::add_usage(left.as_ref(), right.as_ref()),
            _ => left.or(right),
        }
    }
}

/// Stream event payload for text start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextStartEvent {
    /// Unique identifier.
    pub id: String,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for text delta.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextDeltaEvent {
    /// Unique identifier.
    pub id: String,
    /// Text content.
    pub text: String,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for text end.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextEndEvent {
    /// Unique identifier.
    pub id: String,
    /// Authoritative complete text; replaces accumulated deltas when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for reasoning start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningStartEvent {
    /// Unique identifier.
    pub id: String,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for reasoning delta.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningDeltaEvent {
    /// Unique identifier.
    pub id: String,
    /// Text content.
    pub text: String,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for reasoning end.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningEndEvent {
    /// Unique identifier.
    pub id: String,
    /// Text content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for tool input start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInputStartEvent {
    /// Unique identifier.
    pub id: String,
    /// Item or tool name.
    pub name: String,
    /// Optional tool namespace prefix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Whether the provider executed this hosted tool server-side.
    #[serde(rename = "providerExecuted", skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for tool input delta.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInputDeltaEvent {
    /// Unique identifier.
    pub id: String,
    /// Item or tool name.
    pub name: String,
    /// Optional tool namespace prefix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Text content.
    pub text: String,
}

/// Stream event payload for tool input end.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInputEndEvent {
    /// Unique identifier.
    pub id: String,
    /// Item or tool name.
    pub name: String,
    /// Optional tool namespace prefix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for tool input error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInputErrorEvent {
    /// Unique identifier.
    pub id: String,
    /// Item or tool name.
    pub name: String,
    /// Optional tool namespace prefix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Raw provider string or payload.
    pub raw: String,
}

/// Stream event payload for tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallEvent {
    /// Unique identifier.
    pub id: String,
    /// Item or tool name.
    pub name: String,
    /// Optional tool namespace prefix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Input payload or arguments.
    pub input: Value,
    /// Whether the provider executed this hosted tool server-side.
    #[serde(rename = "providerExecuted", skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for tool result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResultEvent {
    /// Unique identifier.
    pub id: String,
    /// Item or tool name.
    pub name: String,
    /// Optional tool namespace prefix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Result value.
    pub result: ToolResultValue,
    /// Whether the provider executed this hosted tool server-side.
    #[serde(rename = "providerExecuted", skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for step start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepStartEvent {
    /// Index.
    pub index: usize,
}

/// Stream event payload for step finish.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepFinishEvent {
    /// Index.
    pub index: usize,
    /// Finish reason and provider-reported stop details.
    #[serde(flatten)]
    pub finish: FinishDetails,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for finish.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FinishEvent {
    /// Finish reason and provider-reported stop details.
    #[serde(flatten)]
    pub finish: FinishDetails,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Human-readable message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<AssistantMessage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for media.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaEvent {
    /// Attached media asset.
    pub media: MediaAsset,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Stream event payload for raw.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawEvent {
    /// Data.
    pub data: Value,
}

/// Provider-neutral streaming event emitted by `ai::stream` and `ai::agent_loop`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum StreamEvent {
    /// Compaction variant.
    Compaction(CompactionPart),
    /// Step start variant.
    StepStart(StepStartEvent),
    /// Text start variant.
    TextStart(TextStartEvent),
    /// Text delta variant.
    TextDelta(TextDeltaEvent),
    /// Text end variant.
    TextEnd(TextEndEvent),
    /// Reasoning start variant.
    ReasoningStart(ReasoningStartEvent),
    /// Reasoning delta variant.
    ReasoningDelta(ReasoningDeltaEvent),
    /// Reasoning end variant.
    ReasoningEnd(ReasoningEndEvent),
    /// Tool input start variant.
    ToolInputStart(ToolInputStartEvent),
    /// Tool input delta variant.
    ToolInputDelta(ToolInputDeltaEvent),
    /// Tool input end variant.
    ToolInputEnd(ToolInputEndEvent),
    /// Tool input error variant.
    ToolInputError(ToolInputErrorEvent),
    /// Tool call variant.
    ToolCall(ToolCallEvent),
    /// Tool result variant.
    ToolResult(ToolResultEvent),
    /// Media variant.
    Media(MediaEvent),
    /// Step finish variant.
    StepFinish(StepFinishEvent),
    /// Finish variant.
    Finish(FinishEvent),
    /// Raw variant.
    Raw(RawEvent),
}

impl StreamEvent {
    /// Return the delta text if this event is [`StreamEvent::TextDelta`].
    pub fn as_text_delta(&self) -> Option<&str> {
        match self {
            Self::TextDelta(e) => Some(&e.text),
            _ => None,
        }
    }

    /// Return the reasoning delta text if this event is [`StreamEvent::ReasoningDelta`].
    pub fn as_reasoning_delta(&self) -> Option<&str> {
        match self {
            Self::ReasoningDelta(e) => Some(&e.text),
            _ => None,
        }
    }

    /// Return the tool call event if this event is [`StreamEvent::ToolCall`].
    pub fn as_tool_call(&self) -> Option<&ToolCallEvent> {
        match self {
            Self::ToolCall(e) => Some(e),
            _ => None,
        }
    }

    /// Return the finish event if this event is [`StreamEvent::Finish`].
    pub fn as_finish(&self) -> Option<&FinishEvent> {
        match self {
            Self::Finish(e) => Some(e),
            _ => None,
        }
    }
}

/// The result of a single model call: assembled `message`, optional `usage`, and `finish`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextResponse {
    /// Human-readable message.
    pub message: AssistantMessage,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Finish reason and provider-reported stop details.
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
    /// Replacement.
    pub replacement: Vec<Message>,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

/// A single encrypted checkpoint returned by trigger compaction (`compaction_trigger`).
///
/// Retained history and replacement-window construction belong to the caller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionCheckpointResponse {
    /// Checkpoint.
    pub checkpoint: CompactionPart,
    /// Response ID.
    #[serde(rename = "responseID")]
    pub response_id: String,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

/// Provider-neutral stream of [`StreamEvent`] items with convenience folding methods.
pub struct EventStream {
    inner: Pin<Box<dyn Stream<Item = Result<StreamEvent>> + Send>>,
}

impl EventStream {
    /// Create a new `EventStream`.
    pub fn new(stream: impl Stream<Item = Result<StreamEvent>> + Send + 'static) -> Self {
        Self {
            inner: Box::pin(stream),
        }
    }

    /// Pull the next [`StreamEvent`] from this stream without requiring `futures_util::StreamExt`.
    pub async fn next(&mut self) -> Option<Result<StreamEvent>> {
        self.inner.next().await
    }

    /// Consume the stream and return the assembled answer text.
    ///
    /// Fails with [`crate::AiErrorReason::Incomplete`] (with [`AiError::partial`] populated) if the
    /// model finishes with any reason other than [`crate::FinishReason::Stop`].
    pub async fn collect_text(self) -> Result<String> {
        let response = self.collect_response().await?;
        if let Some(err) = crate::agent_loop::incomplete_answer_error(&response) {
            return Err(err);
        }
        Ok(response.message.text())
    }

    /// Consume the stream and fold it into a [`TextResponse`].
    ///
    /// On a mid-stream failure, attaches any partial text received so far to [`AiError::partial`].
    pub async fn collect_response(mut self) -> Result<TextResponse> {
        let mut fold = ResponseFold::new();
        let mut finished = false;
        while let Some(item) = self.inner.next().await {
            match item {
                Ok(event) => {
                    if finished && !matches!(event, StreamEvent::Raw(_)) {
                        return Err(AiError::invalid_output(
                            "stream",
                            "Provider emitted event after the terminal finish event",
                            None,
                        )
                        .with_partial(fold.partial()));
                    }
                    if matches!(event, StreamEvent::Finish(_)) {
                        finished = true;
                    }
                    fold.push(event);
                }
                Err(err) => return Err(err.with_partial(fold.partial())),
            }
        }
        let partial = fold.partial();
        fold.complete().ok_or_else(|| {
            AiError::new(
                crate::error::AiErrorReason::Provider {
                    problem: crate::error::ProviderProblem::IncompleteStream,
                    retry_after: None,
                },
                "Stream ended without a terminal finish event",
            )
            .with_partial(partial)
        })
    }

    /// Consume a `stream` or `agent_loop` and fold all steps and tool results into [`crate::LoopResponse`].
    pub async fn collect_loop(self) -> Result<crate::agent_loop::LoopResponse> {
        crate::agent_loop::collect_stream(self).await
    }
}

impl Stream for EventStream {
    type Item = Result<StreamEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

#[cfg(all(test, feature = "embedding"))]
mod tests {
    use super::*;

    #[test]
    fn usage_add_sums_experimental_fields() {
        let left = Usage {
            input_tokens: Some(10),
            experimental: Some(ExperimentalUsage {
                input_characters: Some(40),
                plan_credits: Some(1.5),
            }),
            ..Usage::default()
        };
        let right = Usage {
            input_tokens: Some(5),
            experimental: Some(ExperimentalUsage {
                input_characters: Some(20),
                plan_credits: Some(2.25),
            }),
            ..Usage::default()
        };
        let sum = Usage::add(Some(left), Some(right)).unwrap();
        assert_eq!(sum.input_tokens, Some(15));
        assert_eq!(
            sum.experimental,
            Some(ExperimentalUsage {
                input_characters: Some(60),
                plan_credits: Some(3.75),
            })
        );

        let one_sided = Usage::add(
            Some(Usage {
                experimental: Some(ExperimentalUsage {
                    input_characters: Some(7),
                    plan_credits: None,
                }),
                ..Usage::default()
            }),
            Some(Usage::default()),
        )
        .unwrap();
        assert_eq!(
            one_sided.experimental,
            Some(ExperimentalUsage {
                input_characters: Some(7),
                plan_credits: None,
            })
        );
    }
}
