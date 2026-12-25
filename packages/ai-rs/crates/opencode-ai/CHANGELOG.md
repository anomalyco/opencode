# Changelog

All notable changes to `opencode-ai` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this crate adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Anthropic Messages and Bedrock Converse:** attached the `thinking-display-titles-2026-12-01` beta only when `thinking.display` is `"titles"`.
- **Decisions:** Azure OpenAI and Google Vertex AI now expose `decision()` with the `decision` feature.
- **Meta video:** Muse Video 2 (`muse-video-2.0`) generates video through `Meta::from_env().video(...)` on the `meta-video` API, with `MetaVideoOptions` for `previous_video`, `safety_identifier` and `moderation`. `start` and image references go to `reference_images`, video and audio references to `reference_videos` and `reference_audios`, and the result's `/videos/{id}/content` URL downloads with the API key. A host's reported `usage.cost`, such as OpenCode's inference, becomes the cost.
- **OpenAI Transcription:** OpenCode's `jeff-asr` accepts `TranscriptionTimestamps::Segment` or `TranscriptionTimestamps::Word`, requesting `verbose_json` and returning timed segments and words.
- **Bedrock Converse:** user messages and tool results now accept inline audio and `s3://` audio URLs.
- **Cohere Chat:** tool results can include images alongside text, keeping each image with its tool call.
- **Azure without a key:** `AzureBuilder::without_api_key()` sends no Azure key and keeps the caller's `authorization` header, such as a Microsoft Entra ID token, like `apiKey: false` in `@opencode/ai`. A per-request `api_key` still replaces it.
- **Inline audio input:** Chat Completions, Mistral Chat and Meta Responses encode user and tool-result audio as native `input_audio` parts, including Alibaba Chat's data URL format.
- **Bedrock Converse:** user messages and tool results now accept inline video and `s3://` video URLs.
- **Persistent reasoning on OpenAI Responses (experimental):** `OpenAiResponsesOptions::persistent_reasoning(PersistentReasoning::new("24h"))` turns on OpenAI's persistent reasoning (beta). Requests and `/responses/compact` send `reasoning.experimental.persistent` without an effort, add the hosted `clock` tool, and reject `truncation: "auto"`. The `reasoning_deadline`, `current_time_reminder`, `clock_call` and `clock_call_output` items decode as provider-executed tool calls whose results keep the whole item for stateless replay (and drop when persistent reasoning is off). `incomplete_details.reason: "reasoning_deadline_exceeded"` maps to `FinishReason::Stop` (or `FinishReason::ToolCalls` when a function call completed) with the raw reason preserved.

### Changed

- **OpenAI Chat hoisted tool attachments:** image, video, and audio attachments hoisted from tool results into the trailing `user` message now emit a preceding text part with the file's `filename` (when non-empty) so parallel tool results remain distinguishable; PDF `file` parts continue to carry `file.filename` directly.
- **OpenAI Chat `system_updates`:** Chat Completions models declaring `capabilities.system_updates == Some(true)` (such as DeepSeek V4.1-Flash and DeepSeek V4-Pro) now emit mid-conversation system updates as standalone `role: "system"` messages (preserving prefix caches and deferring updates across pending tool calls).

### Removed

- **Breaking: Tool input deltas:** removed `ToolInputDeltaEvent.input`. Delta events now carry only raw `text` fragments without reparsing accumulated JSON; parsed input remains available on the final `ToolCall` event.

### Fixed

- **Chat finish details, hosted tools, and provider/WebSocket parity:** OpenAI Chat now populates `FinishDetails::detail` on `finish_reason: "content_filter"` from `choice.delta.copilot_annotations` and `choice.content_filter_results` (in wire order) and tracks structured `refusal` deltas separately so only `FinishReason::Stop` is rewritten to `FinishReason::ContentFilter` (preserving `length` and `tool_calls`); OpenAI Responses and Open Responses normalize `file_search_call` `"queries": null` to `[]`; post-build `OpenAi::base_url` updates the image API between `JsonEdits` (`https://chatgpt.com/...`) and default multipart edits; post-build `CloudflareAiGateway::base_url` and `CloudflareWorkersAi::base_url` re-derive `/ai/run` for Run APIs (decision, and image on Workers AI); `Debug` for `CloudflareAiGatewayConfig`, `CloudflareWorkersAiConfig`, and `AlibabaConfig` redacts `base_url` via `RedactedOptUrl`; WebSocket upgrade handshakes omit the default HTTP POST `content-type: application/json` unless explicitly set by caller/model headers; and split `TungsteniteChannel` sinks send close code `1009` (`"Message too large"`) when closing after the reader rejects an oversized frame.
- **Compaction, Responses, and xAI Video parity:** `/responses/compact` now lowers `request.cache.ttl` (`prompt_cache_retention` / `prompt_cache_options.ttl`) and merges `http.body` overlays (minus `stream` and `store`) after filtering to the `/compact` contract; OpenAI Responses WebSocket checkpoints prefer non-empty `response.completed` `response.output` while keeping `output_item.done` reasoning items with matching IDs; `open_responses` replays message-level `native` metadata (`itemId`, `status`, `phase`) and `meta_responses` preserves `AssistantMessage.native`; OpenAI, Alibaba, and Meta Responses normalize hosted-tool `"action": null` to `{}` (`web_search_call`, plus `web_search_preview_call` and `computer_call` on OpenAI); Meta Responses rejects missing/non-array `content` and non-object content parts in `response.output_item.done` messages; and xAI Video accepts `queued`/`running`/`processing`/`in_progress`/`completed`/`cancelled`/`canceled` (plus `expired` with a cancelled `phase`), sends `DELETE /videos/{id}` on cancel, and populates `MediaInfo` `width`/`height`.
- **Streaming, request preparation, and edge-case parity with `@opencode/ai`:** deferred emitting `StreamEvent::Raw` until frame stepping succeeds in Anthropic Messages, Bedrock Converse, Cohere Chat, Gemini, Google Interactions, Mistral Chat, and Venice Chat so polling after a terminal `Err` never yields `Ok(Raw)` (and drained queued `Raw`/boundary events before terminal continuation errors in Google Interactions); deduplicated sibling tools by `(type, name)` (last wins at first-seen position, including namespaces and `Message::System` `tools.add`) during request preparation; allowed `AiError::with_http_context` to attach HTTP context to `Unsupported` and backfill missing provider-reported `code` values via `reported_code` (matching `@opencode/ai`'s provider-reported error variants, excluding `Network`); rejected empty URLs in `media_reference` with `InvalidRequest`; matched `http://` and `https://` URIs case-insensitively in Google Interactions images and video; skipped empty `affinity` strings for `x-session-affinity` (Vercel AI Gateway) and `x-grok-conv-id` (xAI Chat) and treated empty `base_url` as unset in Cloudflare shared and Run extraction URL helpers; and enforced `MAX_FRAME_BYTES` on binary WebSocket frames (sending close code `1009` on oversized frames from unsplit `TungsteniteChannel::recv`).
- **OpenCode provider:** registered `mistral-chat` (`metadata_key: "mistral"`) and `seedance-video` (`https://opencode.ai/inference/byteplus/api/v3`, under `video`), and enabled `google` and `mistral` from the `opencode` feature so bundled catalog models no longer silently fall back to `chat-completions`.
- **Vercel AI Gateway:** wrapped the plain Anthropic Messages protocol for `messages` so `anthropic-beta` headers are no longer injected on every request.
- **Cloudflare AI Gateway:** wired `responses` to `openai-responses` (enabling `openai-responses` from the `cloudflare-ai-gateway` feature), and cleared native passthrough `cf-aig-authorization` auth while restoring `cf-aig-gateway-id` when calling `.base_url(...)` on a built handle.
- **Provider handle auth:** `Provider::no_auth()` and `Provider::auth(AuthSource::None)` now suppress per-API auth overrides (`Custom`, `Async`, and `Static`) so built handles such as `Azure`, `AmazonBedrock`, `GoogleVertex`, and `OpenCode` stop sending credentials without an explicit key, while keeping default-constructed providers' per-API auth and preserving each API's header format for a later `.api_key(...)` or per-request `Request::api_key(...)`.
- **Google Vertex AI:** replaced the partial `VertexResponsesProtocol` with the shared `open_responses::api()` and stateless defaults (`store: false`, `include: ["reasoning.encrypted_content"]`).
- **Core parity with `@opencode/ai`:** classified Tencent TokenHub 400001/400003 context-limit errors as `ContextOverflow`; applied `token_quota_exceeded` and `rate_limit exhausted` quota-text exclusions per match instead of across the whole body; normalized tool-schema object roots even when the schema sanitizer is `None`; ignored empty `finish_reason: ""` strings in OpenAI Chat and Mistral Chat streams; summed `Usage::experimental` in batched embedding usage via `loop_runner::add_usage`; preserved the preceding `AssistantMessage::native` when folding async tool results merges adjacent assistant messages; enforced the post-`Finish` stream guard in `Client::generate` (while still allowing trailing `Raw` events); and restricted Open Responses refusal rewrites to `FinishReason::Stop`.
- **TypeScript parity:** `@opencode/ai` now preserves native `JSON.stringify` errors and represents omitted Anthropic server tool-result content as `null` for stateless replay, matching this crate's existing behavior.
- **Tool finalization, loop dispatch, and Vertex Mistral:** gated end-of-stream tool finalization (`openai_chat`, `mistral_chat`, `open_responses`, and `openai_responses` `response.completed`) and `agent_loop` tool dispatch on a shared `Stop | ToolCalls` allowlist so truncated, content-filtered, and unrecognized finish reasons never emit or dispatch unconfirmed tool calls, and delegated Google Vertex Mistral to `MistralChatProtocol`.
- **Unclosed tool calls:** Anthropic Messages, Cohere Chat, and Google Interactions now discard unclosed tool calls at stream end instead of fabricating finalized tool calls without their per-tool stop event.
- **Anthropic Messages and Bedrock Converse:** deferred releasing a completed `ToolCall` event from `content_block_stop` / `contentBlockStop` until the next non-`fallback` block starts or a safe terminal stop reason (`FinishReason::Stop` / `FinishReason::ToolCalls`, excluding Anthropic's `pause_turn`) arrives, so replies cut off by `refusal`, `content_filtered`, `guardrail_intervened`, `max_tokens`, `model_context_window_exceeded`, `pause_turn`, or `schema_enforcement_failed` drop the trailing tool call instead of dispatching it. Anthropic `content_block_stop` frames with `incomplete: true` now drop incomplete tool and compaction blocks without parsing input or emitting `ToolInputEnd` / `ToolInputError` / `ToolCall`, and close incomplete text/thinking blocks without a thinking signature.
- **Anthropic Messages:** `stop_reason: "schema_enforcement_failed"` now maps to `FinishReason::Error` and fails the stream with a retryable `AiErrorReason::Provider` (`IncompleteStream`, code `schema_enforcement_failed`) instead of completing with `FinishReason::Unknown`.
- **OpenAI Chat:** models that need an assistant turn after a tool (Mistral's templates) get the `Done.` bridge before a system update sent as a user message, and consecutive user messages merge into one, as strict templates reject both. A parallel call that reuses another's stream `index` with a new `id` (Ollama) stays a separate call instead of joining the first one's arguments.
- **OpenRouter:** replay `reasoning` and `reasoning_details` after tool calls even when the model declares `reasoning_content`.
- **Amazon Bedrock:** `AmazonBedrockBuilder::no_auth()` sends no credential (no bearer token, no SigV4 signature) and keeps the caller's `authorization` header.
- Enable prompt cache breakpoints for Claude on Microsoft Foundry through Azure Messages.
- Default Responses image detail to `auto` for user messages and tool results so strict providers accept them.
- **Open Responses:** the shared parser now streams raw reasoning as `response.reasoning_text.delta` events arrive instead of waiting for `response.reasoning_text.done`.
- **Cancelling dropped queued generations:** dropping a polling `generate` future or `stream` while a queued media job is still running now spawns a best-effort upstream `cancel` (bounded at 5s on the client `Clock`).
- **Bodiless POST requests:** sent `Content-Length: 0` in `ReqwestTransport` when a `POST` request has no body (such as Google Interactions job cancellations), preventing HTTP 411 responses.

## [0.1.1] - 2026-12-11

### Fixed

- **OpenCode speech language:** OpenCode speech models send `SpeechRequest::language` to OpenCode's inference instead of rejecting it; OpenAI speech still rejects it.
- **Crate license file:** bundled a copy of the MIT `LICENSE` file in the published `opencode-ai` crate tarball.

## [0.1.0] - 2026-12-11

Initial `0.1.0` release of `opencode-ai`, the async Rust port of `@opencode/ai` (Rust 2024 edition, MSRV 1.88). It shares wire formats, defaults, error classification, and recorded replay cassettes with `@opencode/ai`.

### Added

- **Core client and modalities:** `Client` (and top-level `opencode_ai::ai` helpers) covering text (`text`, `generate`, `stream`, `agent_loop`, provider compaction), images (inline, streaming previews, queued jobs, Google Interactions `interactions-images`), video (queued jobs), speech (including xAI and OpenCode), transcription (streaming, timestamps, diarization, queued jobs), decisions, embeddings, and experimental extraction.
- **38 built-in providers behind Cargo features:** `default` enables `rustls-ring`, `openai`, `anthropic`, `google`, `openai-compatible`, and `catalog`. Opt into `all-providers`, `all-media`, `full`, individual provider or modality features, `websocket`, `native-tls`, `experimental`, or `testing` (`TestLlm`, `TestClient`, `compile_request`).
- **Bundled model catalogs:** the `catalog` feature (on by default) bundles models.dev catalogs for OpenAI, Anthropic, and OpenCode.
- **OpenAI Responses WebSockets and async tools:** pooled WebSocket streaming (`websocket` feature) with automatic rotation, idle eviction, and HTTP fallback, plus async tool calls on Responses models (other protocols fold the final result into the running slot).
- **Audio input on OpenAI Responses:** inline audio parts are sent as `input_audio` data URLs, and `audio/pcm` parts include `format: { type: "audio/pcm", sample_rate }` from `MediaInfo::sample_rate`.
- **Video understanding on OpenAI Responses:** `openai::video_read()` declares OpenAI's hosted `video_read` tool (server execution). A video part built with `MediaAsset::from_provider_ref("openai", file_id).media_type("video/mp4")` is sent as `input_video_reference`, and the `video_metadata_call`, `video_metadata_call_output`, `video_read_call` and `video_read_call_output` items come back as provider-executed `video_read` tool calls whose results keep the whole item, so stateless follow-ups replay them unchanged.
- **Custom providers and HTTP hooks:** build custom providers with `Provider::builder` and reusable wire APIs in `opencode_ai::apis`, attach client-wide or per-call `HttpMiddleware`, and configure per-phase HTTP timeouts (`total`, `headers`, `chunk`).
- **Incremental streaming:** pull-based incremental SSE, AWS event-stream, and WebSocket decoders.
- **Intentional Rust API divergences from `@opencode/ai`:**
  - Fluent `IntoFuture` call builders (`client.generate(req).websocket(ws).await?`, `client.agent_loop(req).until(stop).collect().await?`) instead of trailing option arguments, with `Client::close(self)` consuming `self`.
  - Typed per-provider handles (`OpenAi::from_env()`, `Anthropic::from_env()`, `Azure::resource(...).build()?`) that expose only supported modalities at compile time, fallible `try_*` methods on dynamic `Provider`, and `Arc`-backed `Model`.
  - Closed, protocol-validated typed `ProviderOptions` via `.provider_options(...)` (plus `Request::reasoning_effort(...)`) instead of untyped `native` pass-through maps; arbitrary wire JSON overrides go through `HttpOptions::body(serde_json::Value)`.
  - `serde_json::Value` on public request and tool seams, typed open enums (`ServiceTier`, `AnthropicSpeed`, `AspectRatio`, `Resolution`, `SpeechFormat`, `ToolChoiceCapability`, `ReasoningEffort`), `std::time::Duration` for durations and timeouts, and `CompactionContent::{Encrypted, Summary}`.
  - HTTP metadata (`http`, `body`, `status`, `code`, `retry_after`, and predicate helpers) hoisted onto `AiError` so `AiErrorReason` stays minimal.
  - Inherent `.next().await` on all five `*EventStream` types (while still implementing `futures_core::Stream`), `collect_text()` / `collect_response()` / `collect_loop()`, and helper accessors on `StreamEvent`.
  - Unified `Tool::typed::<I>(name, desc)` builder, `Tool::raw(...)`, and `ToolHandler` trait via `Tool::from_handler`.
  - `#[non_exhaustive]` on public enums and open config structs, and uniform `MediaAsset::from_*` constructors with async `from_file` (and explicit `from_file_sync`).

### Changed

- **Minimum Rust version:** raised `rust-version` (MSRV) from `1.85` to `1.88`.
- **Cloudflare AI Gateway decisions:** `CloudflareAiGateway::decision` and `decision_with` now return `Result<Model>` and report missing gateway configuration as `AiErrorReason::ProviderConfiguration`.

### Fixed

- **Array-wrapped Google error bodies:** unwrapped one-element array error envelopes (`[{"error": {...}}]`) returned by Google/Vertex endpoints such as `:streamRawPredict` so `AiError` preserves the provider's `message` and `code`.
- **OpenAI:** skipped default GPT-5 reasoning options when the bundled catalog marks reasoning unsupported (such as `gpt-5-search-api`), and validated `image_generation_call` items before base64 decoding.
- **Anthropic and Amazon Bedrock:** emitted prompt-cache markers on tool-call parts in Anthropic Messages and on media and tool-call parts in Amazon Bedrock Converse, dropped blank text blocks in Bedrock Converse requests, and attached the bundled models.dev catalog to `Anthropic::from_env()`.
- **Media usage, retries, and queued jobs:** included thinking tokens, cache reads, tool-use prompt tokens, and cost metadata in Gemini media usage, ignored empty and negative speech usage headers, preserved job IDs when OpenRouter video or AssemblyAI transcription returns an unknown start status, and routed transcription read retries and polling sleeps through the client `Clock`.
- **Venice and bundled catalogs:** forwarded `VeniceOptions::prompt_cache_key` (respecting cache-affinity gating), and synced the bundled OpenAI and OpenCode catalogs with `@opencode/ai` (including `gpt-6.3-astra`).
- **Authentication and API keys:** resolved async authentication (such as Google ADC) and custom auth hooks in media, embeddings, decisions, extraction, and compaction requests, rejected `"<redacted>"` placeholder API keys with `AiErrorReason::Authentication`, and fell back to environment variables when passed `.api_key("")`.
- **Protocol wrappers and tool normalization:** forwarded effort updates, tool updates, async-tool support, schema sanitizers, and request paths across gateway, Open Responses, and compatible provider routes (Alibaba, Meta, xAI, Z.ai, OpenRouter), aligned Mistral and Bedrock tool-call ID hashing with `@opencode/ai`, and deduplicated flattened tool names by keeping the last definition at its first-seen position.
- **WebSocket pool lifecycle:** cleaned up `WebSocketPool` sessions, transport checkouts, and locks when a stream or execution future is dropped mid-flight, and removed idle session entries after an idle close.
- **Error classification and timeout safety:** stopped classifying non-count unit errors (such as image token or pixel limits) as `MediaLimit`, parsed RFC 9110 HTTP-date `Retry-After` headers, and avoided `Instant` overflow panics on large HTTP/WebSocket timeouts and Google ADC token TTLs.

### Security

- **Cross-origin redirect protection on media downloads:** credentialed media downloads follow redirects manually (up to 10 hops) and drop download headers and middleware when a redirect leaves the original origin.
- **Credential redaction:** `Secret` redacts values as `"<redacted>"` in `Debug`, `Display`, and `Serialize`; `ClientTls` stores `key_pem` and `passphrase` as `Secret`.
- **Debug output redaction:** `Debug` formatting for `HttpContext`, `HttpOptions`, `HttpRequest`, `HttpResponse`, `ExecutedResponse`, `WebSocketHandshake`, `MediaSource`, `Provider`, `Model`, `ApiOverrides`, and `OpenAiBuilder` redacts sensitive headers, query parameters, and URL query credentials, and internal Google ADC credential structs no longer implement `Debug`.
- **Memory safety and frame bounds:** the workspace denies `unsafe_code` and enforces a 16 MiB limit on incoming WebSocket frames.