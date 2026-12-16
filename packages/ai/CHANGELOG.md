# Changelog

All notable changes to `@opencode/ai` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this package adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

The last published release is `2.5.1`. Breaking changes since `2.5.1` are marked **Breaking** under Changed and Removed.

### Added

- **OpenAI Transcription:** OpenCode's `jeff-asr` accepts `timestamps: "segment"` or `"word"`, requesting `verbose_json` and returning timed segments and words.
- **Bedrock Converse:** user messages and tool results now accept inline audio and `s3://` audio URLs.
- **Cohere Chat:** tool results can include images alongside text, keeping each image with its tool call.
- **Inline audio input:** Chat Completions, Mistral Chat and Meta Responses encode user and tool-result audio as native `input_audio` parts, including Alibaba Chat's data URL format.
- **Bedrock Converse:** user messages and tool results now accept inline video and `s3://` video URLs.
- **Promise and Effect entry points:** `@opencode/ai` returns Promises and `AsyncIterable`s with no Effect types in its public surface. `@opencode/ai/effect` exposes the same `ai` namespaces, method names, provider functions, model records, and error types using `Effect`, `Stream`, and `Duration.Input` time options. Extraction and realtime voice live in `@opencode/ai/experimental` (Effect-only).
- **Client lifecycle:** `AI.make({ fetch, middleware, webSocket })` creates an isolated Promise client that can be closed with `dispose()` or `await using`.
- **Providers and modalities:** `@opencode/ai/providers` exports 38 provider functions covering 31 language, 16 image, 13 embedding, 11 decision, 9 speech, 8 transcription, and 7 video providers. `openai`, `anthropic`, and `opencode` bundle their models.dev chat catalogs so `model(id)` uses catalog APIs, limits, costs, and capabilities.
- **Google Interactions images:** select `{ api: "interactions-images" }` on `google()`, `googleVertex()`, or `opencode()` (or import `@opencode/ai/providers/google/interactions-images` or `@opencode/ai/providers/google-vertex/interactions-images`) for background-polled image generation (`generate`, `stream`, `start`, `status`, `result`, `cancel`) and stateful edits via `native.previous_interaction_id`.
- **New media providers:** added DeepInfra images (`@opencode/ai/providers/deepinfra/images`), xAI speech (`@opencode/ai/providers/xai/speech`), and OpenCode speech (`@opencode/ai/providers/opencode/speech`), which sends `language` to OpenCode's inference.
- **Pooled WebSockets for OpenAI Responses:** stream over one open socket per session via `{ webSocket: { session } }`, with `AI.make({ webSocket: true })`, configurable `WebSocket.pool({ rotateAfter, closeIdleAfter, fallback, onEvent, onHandshake, onSend, onReceive })`, and Effect `WebSocket.layer(...)` / `WebSocket.pool(...)`. Pools rotate sockets before OpenAI's 60-minute limit (55 minutes by default), close idle sockets when `closeIdleAfter` is set, enforce a 16 MiB incoming frame limit, and fall back to HTTP on connection failures or close code 1009.
- **Async tools on OpenAI Responses:** tools marked `async: true` send as async function tools on Responses models with `capabilities.tools.async` (including the GPT-6 family in the bundled catalog). Returning `Message.tool({ id, name, result, running: true })` lets the model continue while a later request supplies the final result under the same call ID; other protocols fold the final result into the running slot.
- **Audio input on OpenAI Responses:** inline audio parts are sent as `input_audio` data URLs, and `audio/pcm` parts include `format: { type: "audio/pcm", sample_rate }` from `media.info.sampleRate`.
- **Persistent reasoning on OpenAI Responses (experimental):** `native: { experimental: { persistentReasoning: { deadline: "24h" } } }` turns on OpenAI's persistent reasoning (beta). Requests and `/responses/compact` send `reasoning.experimental.persistent` without an effort, add the hosted `clock` tool, and reject `truncation: "auto"`. The `reasoning_deadline`, `current_time_reminder`, `clock_call` and `clock_call_output` items decode as provider-executed tool calls whose results keep the whole item for stateless replay (and drop when persistent reasoning is off). `incomplete_details.reason: "reasoning_deadline_exceeded"` maps to `"stop"` (or `"tool-calls"` when a function call completed) with the raw reason preserved.
- **Video understanding on OpenAI Responses:** `videoRead()` from `@opencode/ai/providers/openai` declares OpenAI's hosted `video_read` tool (server execution). A video part built with `Media.ref("openai", fileID, "video/mp4")` is sent as `input_video_reference`, and the `video_metadata_call`, `video_metadata_call_output`, `video_read_call` and `video_read_call_output` items come back as provider-executed `video_read` tool calls whose results keep the whole item, so stateless follow-ups replay them unchanged.
- **Custom wire APIs:** `@opencode/ai/apis` exports 11 reusable APIs (`ChatCompletions`, `Responses`, `Messages`, `Gemini`, `Interactions`, `Converse`, `CohereChat`, `MistralChat`, `OpenAIImages`, `OpenAIEmbeddings`, `SystemOne`) for `Provider.make(...)`. `Api.make` wraps custom language transports in one async generator or Effect `Stream` with normalized requests, resolved `context.apiKey`, and client middleware.
- **Native option pass-through:** unknown keys in `native` pass through as written on every language and media API.
- **Runnable examples:** added Promise and Effect examples in `packages/ai/examples/`, tested offline against recorded cassettes.

### Changed

- **OpenAI Chat streaming:** added a fast-path decoder for common SSE delta frames to reduce per-chunk CPU overhead.
- **OpenAI Chat `systemUpdates`:** Chat Completions models declaring `capabilities.systemUpdates: true` (such as DeepSeek V4.1-Flash and DeepSeek V4-Pro) now emit mid-conversation system updates as standalone `role: "system"` messages (preserving prefix caches and deferring updates across pending tool calls).

- **Breaking: Error reasons moved onto `AIError`:** standalone error classes (`InvalidRequestError`, `RateLimitError`, `AuthenticationError`, `QuotaExceededError`, `ContentPolicyError`, `AnswerCutOffError`, `ProviderInternalError`, `TransportError`, `InvalidProviderOutputError`, `UnknownProviderError`, `TimeoutError`, `JobIncompleteError`, `UnsupportedOperationError`, `ProviderConfigurationError`) are now static members of `AIError` (`AIError.RateLimit`, `AIError.InvalidRequest`, `AIError.Incomplete`, and so on). Tag renames: `ContentPolicy` to `ContentFilter`, `ProviderInternal` and `UnknownProvider` to `Provider` (with `problem: "internal" | "incomplete-stream" | "unknown"`), `Transport` to `Network`, `InvalidProviderOutput` to `InvalidOutput`, `UnsupportedOperation` to `Unsupported`, and `AnswerCutOff` to `Incomplete`. `ProviderConfiguration` is now an `AIError` reason, and `ContextOverflow`, `PayloadTooLarge`, `MediaLimit`, and `InvalidReasoning` are dedicated reasons.
- **Breaking: Effect layer renames:** `AI.fetchLayer` is now `AI.layerFetch`, `AI.middleware` is now `AI.layerMiddleware`, and `TestLLM.testLayer` is now `TestLLM.layer`.
- **Breaking: Provider entry points and model creation:** `Provider` is exported from `@opencode/ai` and `@opencode/ai/effect` instead of `@opencode/ai/providers`. `LanguageModel` is a type only; create models from a provider or a provider path's `model` export. Every provider path exports `Settings` (and `model` for language providers). `Provider.make` throws `AIError` (`ProviderConfiguration`) when two APIs share a name.
- **Breaking: Plain `Media.Asset` records:** `Media.Asset` no longer has instance I/O methods or `kind`, `expiresAt`, `headers`, and `middleware` properties. Use `ai.bytes`, `ai.base64`, `ai.dataUrl`, `ai.chunks`, `ai.materialize`, `ai.file`, and `ai.write` on both entry points.
- **Breaking: `ai.text` input and completion:** `ai.text` accepts plain input only (no `tools` and no built `LLMRequest`; pass built requests to `ai.generate`, `ai.stream`, or `ai.loop`). Any finish reason other than `stop` fails with `AIError` (`Incomplete`), carrying `error.reason.finish` and `error.partial`.
- **Breaking: String tool results default to text:** `Message.tool(...)` and `ToolResultValue.make(...)` encode string results as `{ type: "text" }` by default instead of JSON.
- **Breaking: `TextPart.make` input shape:** `TextPart.make` now accepts the part as an object.
- **Breaking: Local validation and disposed clients:** calling any method on a disposed `AI.make(...)` client fails with `AIError` (`InvalidRequest`: `"client is disposed"`). Duplicate sibling tool names in `ai.request` (including inside namespaces) and invalid media bounds (image `n <= 0`, video `duration <= 0`, speech `speed <= 0`, transcription `speakers <= 0`, empty embedding `values`, embedding `dimensions <= 0`) fail locally with `AIError` (`InvalidRequest`).
- **Breaking: Interactions image API name:** renamed the Google Interactions image API identifier from `google-interactions-images` to `interactions-images`.
- **Stream decoding:** reduced allocations when decoding wire events and folding response streams.

### Removed

- **Breaking: Structured output:** removed `ai.object`, the `schema` option on `generate`, `stream`, and `loop`, and `ObjectResponse`.
- **Breaking: Internal entry point:** removed the `@opencode/ai/internal` export.
- **Breaking: `openaiCompatibleResponses`:** removed `openaiCompatibleResponses` and `@opencode/ai/providers/openai-compatible-responses`. Use `openaiCompatible({ baseURL }).model(id, { api: "responses" })` or `@opencode/ai/providers/openai-compatible/responses`.
- **Breaking: Legacy error and type aliases:** removed `error.details`, `AIErrorDetails`, `AIErrorKind`, per-kind `*ModelOptions` aliases (`ImageModelOptions`, `VideoModelOptions`, `SpeechModelOptions`, `TranscriptionModelOptions`, `DecisionModelOptions`, `EmbeddingModelOptions`, `ExtractionModelOptions`), `ToolOutput`, `CollectResult`, `ToolSettlement`, `LanguageModelInput`, and `LanguageModelNativeOptions` in favor of `ModelOptions`, `NativeOptionsOf`, `Collected`, and `ToolResultValue`.

### Fixed

- Classify HTTP 5xx responses with authentication error codes as retryable provider errors instead of non-retryable authentication errors.
- **OpenRouter:** replay `reasoning` and `reasoning_details` after tool calls even when the model declares `reasoning_content`.
- Enable prompt cache breakpoints for Claude on Microsoft Foundry through Azure Messages.
- Default Responses image detail to `auto` for user messages and tool results so strict providers accept them.
- **Open Responses:** the shared parser now streams raw reasoning as `response.reasoning_text.delta` events arrive instead of waiting for `response.reasoning_text.done`.
- **Aborting queued media generations:** `generate` and `stream` now issue a best-effort upstream `cancel` (bounded at 5s and never masking the abort) when interrupted or aborted while a queued job is still running.
- **Array-wrapped Google error bodies:** unwrapped one-element array error envelopes (`[{"error": {...}}]`) returned by Google/Vertex endpoints such as `:streamRawPredict` so `AIError` preserves the provider's `message` and `code`.
- **Promise API surface:** removed remaining Effect types from `@opencode/ai`, `@opencode/ai/apis`, `@opencode/ai/providers`, and `@opencode/ai/providers/*`, enforced during type-checking.
- **HTTP timeouts, retries, and overlays:** validated `http.timeout` values, populated `timeoutMs` on `AIError.Timeout`, trimmed whitespace on `retry-after` and `retry-after-ms` headers, preserved defined fields and merged `query`/`headers` in `api.with(...)`, and stripped `stream` and `store` from `http.body` overlays on OpenAI Responses `/compact` requests.
- **Errors, costs, and tool outputs:** populated provider error `code` in `withContext`, clamped visible output and fresh input token counts at zero during cost calculation, and normalized `undefined` JSON tool outputs to the empty placeholder.
- **Provider auth and `Secret` inputs:** preserved provider-specific auth headers on per-request `apiKey` overrides (including Google Vertex Express Mode `x-goog-api-key`), accepted `Secret` inputs across Bedrock, Google Vertex, and `authToken` settings, typed Anthropic native options on Cloudflare AI Gateway's `anthropic/` routes, and passed provider keys to `Api.make` APIs while still rejecting an empty explicit key.
- **WebSocket transport and pool lifecycle:** added idle timeout enforcement to direct WebSocket transports, removed `WebSocketPool` session entries after an idle close, ignored errors from rejected socket closes, and bounded oversized frame error payloads.
- **Tools and testing:** forwarded `context.signal` to Promise tools in `ToolRuntime.dispatch`, fixed `AI.layerMiddleware` and Promise media method generic types, and served `generate` from a stubbed `stream` in `TestAI`.
- **Provider edge cases:** downloaded Gemini Omni videos delivered as Files API URIs, reported blocked Gemini images as `AIError` (`ContentFilter`), surfaced withheld-image warnings on Gemini and xAI image responses, marked expired MiniMax videos as failed, accepted `n: 1` for Z.ai images, dropped blank text blocks in Amazon Bedrock Converse requests, and skipped reasoning-only empty assistant messages in OpenAI Chat Completions.
- **OpenAI Responses and embeddings:** skipped default GPT-5 reasoning options when the bundled catalog marks reasoning unsupported (such as `gpt-5-search-api`), omitted `tool_choice` when no tools are provided or added on Responses routes, validated `image_generation_call` items before base64 decoding, and failed with `AIError` (`InvalidOutput`) on base64 embeddings whose byte length is not a multiple of 4.
- **Prompt caching and cache write pricing:** emitted prompt-cache markers on tool-call parts in Anthropic Messages and on media and tool-call parts in Amazon Bedrock Converse, and priced cache writes using the request's configured cache TTL when per-TTL write rates are defined.
- **Media usage, uploads, and queued jobs:** included thinking tokens, cache reads, tool-use prompt tokens, and native fields in Gemini media usage, ignored empty and negative speech usage headers, forwarded body and `http.query` parameters on media prepare uploads, and preserved job IDs when OpenRouter video or AssemblyAI transcription returns an unknown start status.
- **Venice, Cohere, and Mistral:** forwarded `promptCacheKey` and preserved `toolChoice.disableParallelToolUse` in Venice Chat, failed Cohere Chat streams with `AIError` (`Provider`) on `ERROR` and `TIMEOUT` finish reasons, and serialized `undefined` tool-call inputs as `{}` in Mistral Chat and Cohere Chat.
- **Amazon Bedrock and Cloudflare AI Gateway:** treated `apiKey: null` like an omitted key in `amazonBedrock()`, and kept Workers AI compatibility settings when creating `workers-ai/*` models via `@opencode/ai/providers/cloudflare-ai-gateway`.
- **`apiKey: false` on Azure and Google Vertex:** Azure keeps the caller's `authorization` header instead of removing it, and Google Vertex no longer throws, uses no Express Mode key or Application Default Credentials, and serves Chat, Responses, Messages and Mistral, so a bearer token in `headers` authenticates every API.

### Security

- **Cross-origin redirect protection on media downloads:** credentialed media downloads now follow redirects manually (up to 10 hops) and strip asset download headers and middleware when a redirect leaves the original origin.