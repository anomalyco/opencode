# Changelog

All notable changes to `opencode-ai` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this crate adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

Initial `0.1.0` release of `opencode-ai`, the async Rust port of `@opencode/ai` (Rust 2024 edition, MSRV 1.85). It shares wire formats, defaults, error classification, and recorded replay cassettes with `@opencode/ai`.

### Added

- **Core client and modalities:** `Client` (and top-level `opencode_ai::ai` helpers) covering text (`text`, `generate`, `stream`, `agent_loop`, provider compaction), images (inline, streaming previews, queued jobs, Google Interactions `interactions-images`), video (queued jobs), speech (including xAI and OpenCode), transcription (streaming, timestamps, diarization, queued jobs), decisions, embeddings, and experimental extraction.
- **38 built-in providers behind Cargo features:** `default` enables `rustls-ring`, `openai`, `anthropic`, `google`, `openai-compatible`, and `catalog`. Opt into `all-providers`, `all-media`, `full`, individual provider or modality features, `websocket`, `native-tls`, `experimental`, or `testing` (`TestLlm`, `TestClient`, `compile_request`).
- **Bundled model catalogs:** the `catalog` feature (on by default) bundles models.dev catalogs for OpenAI, Anthropic, and OpenCode.
- **OpenAI Responses WebSockets and async tools:** pooled WebSocket streaming (`websocket` feature) with automatic rotation, idle eviction, and HTTP fallback (retrying the socket after 5 minutes, or the server's `Retry-After` when longer, except after a refused upgrade or close code 1009), plus async tool calls on Responses models (other protocols fold the final result into the running slot).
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

### Security

- **Cross-origin redirect protection on media downloads:** credentialed media downloads follow redirects manually (up to 10 hops) and drop download headers and middleware when a redirect leaves the original origin.
- **Credential redaction:** `Secret` redacts values as `"<redacted>"` in `Debug`, `Display`, and `Serialize`; `ClientTls` stores `key_pem` and `passphrase` as `Secret`.
- **Memory safety and frame bounds:** the workspace denies `unsafe_code` and enforces a 16 MiB limit on incoming WebSocket frames.