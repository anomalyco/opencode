# `ai` Public Interface (`packages/ai-blood`)

Public contract for the `ai` Blood library (`namespace ai`, pinned to Blood `0.0.30` in `scripts/pins.env`). All wire encoders, decoders, protocol state structs, SigV4 helpers, catalog/cost parsers, and raw HTTP request structs are `priv`; callers interact with the high-level `http.Client`-backed functions below or the minimal `ai.codec` escape hatch.

## Services, TLS, and Capabilities

- **No `provide`, no FFI, no `std.Unsafe`** inside `ai`.
- Network operations declare `needs { http.Client, std.sys.Clock }` and `fails { Error }`.
- Environment credential helpers (`Provider.with_env`, `Provider.from_env`) declare `needs { std.sys.Env }` and `fails { Error }`.
- **TLS wiring (caller-supplied):**
  - Production: `http.Client.Host, tls.awslc.Sys, tls.awslc.Live` (`tls.awslc` requires `allow_ffi: true`).
  - Tests: `http.Client.Stub(move stub), std.sys.Clock.Fixed` (no sockets/TLS/FFI) or `tls.Unaudited`.
  - No TLS: `tls.Disabled` (with `http.Client.Reactor` for cleartext `http://` or private IPs).
- **Bedrock SigV4:** `amazon_bedrock` signs requests with unaudited `std.crypto` (`sha256` and `hmac_sha256`) using `std.sys.Clock.wall()` (or `now_unix_s` in `ai.codec.encode_request`).
- **Timeouts:** option structs default to `http.ClientTimeout { connect_ms: 10_000, headers_ms: 300_000, total_ms: 0, idle_ms: 900_000 }` (matching `@opencode/ai`).
- **Retries:** built-in AI-aware retry (`RetryOptions`, default `max_retries: 2`) retries `RateLimit` (`429`), overloaded (`529`), transient `5xx`/network/timeout failures, and pre-first-event SSE errors, honoring `x-should-retry`, `retry-after-ms`, and `Retry-After`. Billed media submits (`image`/`video`/`transcription` `start`, `speech.generate`), `decide`, and `ai.experimental.extract` retry only when clearly unexecuted (rate limits, `503`/`529`, DNS/connect failure, or explicit `x-should-retry: true`); `cancel` never retries; `embed` and `status`/`result` polls use standard retry. Never retries `Cancelled`, `ContentFilter`, or `QuotaExceeded`. Sleeps are sliced to observe `std.tasks.scope_cancelled()`.

## Providers, Auth, and Models (`src/provider.blood`, `src/media_client.blood`)

- `pub enum TextProtocol`: `OpenAiResponses`, `OpenAiChat`, `Anthropic`, `Google`, `GoogleInteractions`, `BedrockConverse`, `Cohere`, `MistralChat`.
- `pub enum Auth`: `Unset` (default on all provider option structs, including `CompatibleOptions`), `Keyless`, `ApiKey { key: std.Redacted<str> }`, `Bearer { token: std.Redacted<str> }`, `Aws { access_key_id: std.Redacted<str>, secret_access_key: std.Redacted<str>, session_token: Option<std.Redacted<str>> = .None }`. `Provider.with_env` populates credentials only when `auth` is `.Unset`. Building a request with `.Unset` or an empty explicit credential (`ApiKey`, `Bearer`, or AWS `access_key_id`/`secret_access_key`) fails immediately with `ErrorKind.Authentication` before any HTTP call; pass `auth: .Keyless` for unauthenticated endpoints.
- `pub struct Provider`, `pub struct Model` (opaque fields).
- `pub struct Compatibility` (all fields `Option`, defaulting to `.None` to keep the provider preset's default): `use_max_tokens: Option<bool>`, `emit_strict: Option<bool>`, `include_stream_usage: Option<bool>`, `send_developer_role: Option<bool>`, `reasoning_field: Option<str>` (empty string ignored; reserved OpenAI Chat fields `role`, `content`, `refusal`, and `tool_calls` fail with `ErrorKind.InvalidRequest`).
- `pub struct Header { pub name: str, pub value: str }` (`src/transport.blood`).
- `pub struct QueryParam { pub name: str, pub value: str }` (`src/sigv4.blood`).
- Option structs: `ProviderOptions`, `CompatibleOptions`, `AlibabaOptions`, `BedrockOptions`, `AzureOptions`, `CloudflareAiGatewayOptions`, `CloudflareWorkersAiOptions`, `VertexOptions`.

### Provider and Model Methods

- `Provider.ids() -> Vec<str>`
- `Provider.default_base_url(id: str, protocol: Option<TextProtocol> = .None) -> Option<str>` (pure; static text and media-only presets, including `moonshot` alias and `cohere` native v2 default)
- `Provider.default_env_key(id: str) -> Option<str>` (pure; primary env var name for static text and media-only presets, including `moonshot` alias)
- `Provider.new(id: str, move auth: Auth, options: ProviderOptions = ProviderOptions {}) -> Provider fails { Error }`
- `Provider.from_env(id: str, options: ProviderOptions = ProviderOptions {}) -> Provider needs { std.sys.Env } fails { Error }`
- `Provider.with_env(move provider: Provider) -> Provider needs { std.sys.Env } fails { Error }`
- `Provider.id(provider: Provider) -> str`
- `Provider.model(provider: Provider, id: str) -> Model`
- `Provider.image(provider: Provider, id: str, api: Option<ImageProtocol> = .None) -> Model fails { Error }`
- `Provider.video(provider: Provider, id: str, api: Option<VideoProtocol> = .None) -> Model fails { Error }`
- `Provider.speech(provider: Provider, id: str, api: Option<SpeechProtocol> = .None) -> Model fails { Error }`
- `Provider.transcription(provider: Provider, id: str, api: Option<TranscriptionProtocol> = .None) -> Model fails { Error }`
- `Provider.embedding(provider: Provider, id: str, api: Option<EmbeddingProtocol> = .None) -> Model fails { Error }`
- `Provider.decision(provider: Provider, id: str, api: Option<DecisionProtocol> = .None) -> Model fails { Error }`
- `Model.id(model: Model) -> str`
- `Model.provider_id(model: Model) -> str`
- `Model.with_compatibility(move model: Model, compatibility: Compatibility) -> Model`

### Named Provider Constructors

All constructors are pure (no `std.sys.Env`); chain `.with_env()?` to load credentials from the environment:

- Standard (`ProviderOptions`): `anthropic`, `assemblyai`, `baseten`, `byteplus`, `cartesia`, `cerebras`, `cohere`, `deepgram`, `deepinfra`, `deepseek`, `digitalocean`, `elevenlabs`, `fireworks`, `google`, `groq`, `meta`, `minimax`, `mistral`, `moonshot`, `openai`, `opencode`, `openrouter`, `togetherai`, `typesafe_ai`, `venice`, `vercel_ai_gateway`, `volcengine`, `xai`, `zai`, `zai_coding_plan`.
- Compatible (`base_url: str, options: CompatibleOptions = ...`): `openai_compatible`, `anthropic_compatible`.
- Cloud (typed options): `alibaba(AlibabaOptions)`, `amazon_bedrock(BedrockOptions)`, `azure(AzureOptions)`, `cloudflare_ai_gateway(CloudflareAiGatewayOptions)`, `cloudflare_workers_ai(CloudflareWorkersAiOptions)`, `google_vertex(VertexOptions)`.

## Text, Streaming, Tool Loops, and Compaction (`src/client.blood`)

- `text(model: Model, prompt: str, options: TextOptions = TextOptions {}) -> str`
- `generate(model: Model, messages: Vec<Message>, options: TextOptions = TextOptions {}) -> TextResponse`
- `stream(model: Model, messages: Vec<Message>, options: TextOptions = TextOptions {}) -> TextStream`
- `agent_loop(model: Model, messages: Vec<Message>, options: LoopOptions, run_tool: LoopToolCall -> ToolOutput) -> TextResponse`
- `append_step(move messages: Vec<Message>, step: TextResponse, results: Vec<ToolOutput>) -> Vec<Message> fails { Error }`
- `can_compact(model: Model) -> bool`
- `compact(model: Model, input_json: str, options: CompactOptions = CompactOptions {}) -> CompactResponse`

### `TextStream` (must-consume `pub linear struct`)

- `TextStream.next(mut stream: TextStream) -> Option<StreamEvent> needs { http.Client } fails { Error }`
- `TextStream.collect(move stream: TextStream) -> TextResponse needs { http.Client } fails { Error }`
- `TextStream.close(move stream: TextStream) needs { http.Client }`

### Options and Response Types

- `RetryOptions`, `TextOptions`, `LoopOptions`, `CompactOptions`
- `TextResponse` with `TextResponse.text(TextResponse) -> str` and `TextResponse.pending_calls(TextResponse) -> Vec<PendingCall>`
- `ToolOutput` (`Ok`, `Error`, `Parts`)
- `LoopToolCall`, `ToolInputError`, `PendingCall` (`src/agent_loop.blood`)
- `CompactOutputItem`, `CompactResponse` (`src/extras.blood`)

## Schema, Caching, Reasoning, and Errors (`src/schema.blood`, `src/cache_policy.blood`)

- Messages & parts: `Role`, `MediaPart`, `ToolResultPart`, `Part`, `Message` (`Message.user`, `Message.assistant`, `Message.system`, `Message.tool`).
- Tools: `Tool`, `ToolChoice`.
- Streaming & finish: `StreamEvent`, `FinishReason` (`FinishReason.wire`), `FinishMode` (`RequireReason`, `AllowPartial`).
- Usage: `Usage` (`Usage.add`).
- Reasoning: `ReasoningEffort` (`wire`, `parse`), `ReasoningWire`, `RequestReasoning`, `AnthropicRequestOptions`.
- Prompt caching: `CacheTtlUnit`, `CacheTtl` (`wire`, `parse`), `CacheHintKind`, `CacheHint` (`ephemeral`, `persistent`), `CacheMessageRule`, `CachePolicyConfig`, `CachePolicy`.
- Errors: `ErrorKind`, `Error` (`impl std.Show`, `Error.is_retryable`, `Error.is_context_overflow`).

## Media, Embeddings, Decisions, and Extraction (`src/media_client.blood`)

All network functions below require `needs { http.Client, std.sys.Clock }` and `fails { Error }` (except `ai.transcription.cancel`, which has no `needs` and fails with `Error`). Polling uses `PollPolicy` (`src/poll.blood`) and `MediaJobOptions`.

- **Images (`src/images.blood`):** `ai.image.{start, generate, status, result, cancel}`; types `ImageOptions`, `ImageProtocol`, `OpenAiImageInput`, `GeneratedImage`, `ImageJobStatus` (`is_terminal`), `ImageResponse`.
- **Video (`src/video.blood`):** `ai.video.{start, generate, status, result, cancel}`; types `VideoOptions`, `VideoProtocol`, `VideoJobStatus`, `VideoAsset`, `VideoJobSnapshot`.
- **Speech (`src/audio.blood`):** `ai.speech.generate`; types `SpeechOptions`, `SpeechProtocol`, `SpeechResponse` (raw `bytes: Vec<u8>` + `media_type: str`).
- **Transcription (`src/audio.blood`):** `ai.transcription.{start, generate, status, result, cancel}`; types `TranscriptionOptions`, `TranscriptionTimestamps`, `TranscriptionProtocol`, `TranscriptSegment`, `TranscriptionResponse`.
- **Embeddings (`src/embeddings.blood`):** `embed(model, inputs, options = EmbedOptions {}) -> EmbeddingResponse`; types `EmbedOptions`, `EmbeddingProtocol`, `EmbeddingVector`, `EmbeddingUsage`, `EmbeddingResponse`.
- **Decisions (`src/decisions.blood`):** `decide(model, input, questions, options = DecisionOptions {}) -> DecisionResponse`; types `DecisionOptions`, `DecisionProtocol`, `DecisionKind`, `DecisionErrorReason`, `DecisionMediaPlacement`, `DecisionChoiceValue`, `DecisionChoice`, `DecisionLevel`, `DecisionQuestion`, `DecisionPart`, `DecisionOption`, `DecisionAnswer`, `DecisionResponse`.
- **Experimental extraction (`src/extras.blood`):** `ai.experimental.extract(model, state, fields, options = ExtractOptions {}) -> ExtractionResponse` (Cloudflare Workers AI; may change without compatibility guarantees); types `ExtractOptions`, `ExtractionFieldSpec`, `ExtractionAnswer`, `ExtractionResponse`.

## Low-Level Codec (`ai.codec`)

Defined in `src/codec.blood` for custom transports (such as non-blocking reactors) and pure decode benchmarks. Uses `http.ClientRequest` directly (no custom HTTP request structs).

```blood
pub struct ai.codec.Continuation {
    pub interaction_id: str,
    pub continuation_token: str,
}

pub struct ai.codec.Decoder { /* priv fields */ }

pub fn ai.codec.encode_request(
    model: Model,
    messages: Vec<Message>,
    options: TextOptions = TextOptions {},
    now_unix_s: Option<i64> = .None,
) -> http.ClientRequest fails { Error }

pub fn ai.codec.classify_error(
    protocol: TextProtocol,
    status: u16,
    headers: Vec<Header>,
    body: str,
    now_ms: u64 = 0u64,
) -> Error

pub fn ai.codec.Decoder.new(protocol: TextProtocol) -> ai.codec.Decoder
pub fn ai.codec.Decoder.for_model(model: Model) -> ai.codec.Decoder fails { Error }
pub fn ai.codec.Decoder.feed_sse(mut decoder: ai.codec.Decoder, event: str, data: str, mut out: Vec<StreamEvent>) fails { Error }
pub fn ai.codec.Decoder.feed_bytes(mut decoder: ai.codec.Decoder, bytes: [u8], mut out: Vec<StreamEvent>) fails { Error }
pub fn ai.codec.Decoder.finish(mut decoder: ai.codec.Decoder, mut out: Vec<StreamEvent>, mode: FinishMode = .RequireReason) fails { Error }
pub fn ai.codec.Decoder.finish_reason(decoder: ai.codec.Decoder) -> Option<FinishReason>
pub fn ai.codec.Decoder.raw_finish(decoder: ai.codec.Decoder) -> str
pub fn ai.codec.Decoder.usage(decoder: ai.codec.Decoder) -> Usage
pub fn ai.codec.Decoder.pending_continuation(decoder: ai.codec.Decoder) -> Option<ai.codec.Continuation>
```

- `feed_bytes` handles SSE framing via `http.SseParser` (filtering `"null"` and `": keepalive"` proxy keepalives) and binary AWS event-stream framing for `BedrockConverse`.
- `feed_sse` accepts one already-framed SSE `(event, data)` pair without stripping proxy keepalives, and classifies named `error` events into `Error`.
- `finish` with `.RequireReason` fails with `ErrorKind.IncompleteStream` on a truncated AWS event-stream frame or missing terminal finish reason.

## Known Scope Gaps

- No realtime voice negotiation and no WebSocket transport in `ai.stream` (`http.Client` is HTTP-only).
- No incremental `ai.speech.stream`, `ai.image.stream`, `ai.video.stream`, or `ai.transcription.stream` yet.
- `http.SseParser` on Blood `0.0.30` caps single SSE lines at 1 MiB and single event `data` payloads at 4 MiB.
