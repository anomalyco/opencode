# AI Rust Package Guide

`@opencode/ai` (`packages/ai`) and `opencode-ai` (`packages/ai-rs`) must stay in sync at all times. See `packages/ai/AGENTS.md` for the TypeScript side and full shared details.

## Sync with `@opencode/ai` (`packages/ai`)

- **Same capabilities, wire behavior, and cassettes.** `@opencode/ai` (`packages/ai`) and `opencode-ai` (`packages/ai-rs`) stay in sync on capabilities, wire formats, defaults, error classification, providers, models, and cassettes. Any behavioral, wire, or provider change ships in both libraries (in the same PR, or a linked follow-up PR opened at the same time).
- **Bundled catalogs.** `crates/opencode-ai/catalog/*.json` are generated copies of `packages/ai/src/providers/catalog/*.json`. Never edit or sync them by hand—run `bun run --cwd packages/ai catalog` (or `bun run catalog` in `packages/ai`), which writes both sides together from models.dev.
- **Keep changelogs in step.** Any user-facing change adds a line under `## [Unreleased]` in `packages/ai-rs/crates/opencode-ai/CHANGELOG.md` in the same PR, and shared changes update `packages/ai/CHANGELOG.md` to match. Append to existing subsections (`Added`, `Changed`, `Fixed`, `Removed`) without duplicating them; released `## [X.Y.Z]` sections are immutable.
- **Idiomatic per language.** Rust uses Rust-idiomatic public API shapes rather than mirroring TypeScript literally. Every intentional public API divergence is listed under **Divergences from `@opencode/ai`** below — keep that list current.
- **Mirrored examples.** Examples mirror each other (`packages/ai-rs/crates/opencode-ai/examples/<topic>_<name>.rs` ↔ `packages/ai/examples/<topic>/<name>.ts`) with the same `#region` ids and the same cassettes. Because `packages/ai-rs` is a virtual workspace, examples live flat inside `crates/opencode-ai/examples/` so Cargo auto-discovers them with no `[[example]]` entries and parallel PRs do not conflict on `Cargo.toml`. Each example file carries its own `#[cfg(test)]` cassette test, run in CI by `cargo test --examples` against the same cassette as the TS example. Intentional parity differences: Rust has 14 additional per-provider examples (`providers_alibaba.rs`, `providers_amazon_bedrock.rs`, `providers_anthropic.rs`, `providers_anthropic_cache.rs`, `providers_anthropic_compatible.rs`, `providers_anthropic_pdf.rs`, `providers_azure.rs`, `providers_google.rs`, `providers_google_vertex.rs`, `providers_meta.rs`, `providers_minimax.rs`, `providers_moonshot.rs`, `providers_tier1_fleet.rs`, `providers_zai.rs`) showcasing typed provider handles and options; TS has Effect-only `tutorial.ts`.

## Divergences from `@opencode/ai`

- **`IntoFuture` call builders instead of trailing option arguments.** `Client` / `ai` / media sub-client verbs return fluent `IntoFuture` call builders (`client.generate(req).websocket(ws).await?`, `client.agent_loop(req).until(stop).collect().await?`) instead of `*_with` method pairs or trailing `options?` arguments. `Client` implements `Default` and consumes `self` in `Client::close(self)`.
- **Typed per-provider handles instead of one dynamic provider object.** Built-in providers expose typed structs (`OpenAi::from_env()`, `Anthropic::from_env()`, `ElevenLabs::from_env()`, `Azure::resource(...).build()?`) exposing only the modalities and named APIs each provider serves, so unsupported modalities fail at compile time instead of panicking. Dynamic custom `Provider` values expose fallible `try_model` / `try_image` / … methods. `Model` is `Arc`-backed for O(1) cloning.
- **Uniform `ai::*` modality sub-clients.** `ai::image()`, `ai::video()`, `ai::speech()`, `ai::transcription()` all return modality sub-clients; extraction runs via `client.extract(req)` / `ai::extract(req)`.
- **Experimental realtime session negotiation.** `Realtime.connect` maps to `Client::realtime_connect` / `ai::realtime_connect` (returning `RealtimeConnectCall`), the `Realtime.engines` records map to the `#[non_exhaustive]` `RealtimeEngine` enum (plus `REALTIME_ENGINES`), and `RealtimeConnectInput::session` takes `Option<serde_json::Value>` (returning `AiErrorReason::InvalidRequest` at runtime for non-objects).
- **Closed typed `NativeOptions` instead of untyped `native` pass-through.** Requests accept typed, protocol-validated per-provider option structs via `.native(...)` (plus portable `TextRequest::reasoning(...)`, matching TS's `reasoning` with `ReasoningEffort::Other` passed through unclamped) instead of untyped `native` / `native_entry` / `.extra(...)` maps; passing options for the wrong protocol returns `AiErrorReason::InvalidRequest`. Raw wire JSON overrides go through the single `HttpOptions::body(serde_json::Value)` escape hatch.
- **No `serde_json::Map<String, Value>` on public request/tool seams.** `HttpOptions::body`, `Tool::raw`, and `ToolDefinition::input_schema` take `serde_json::Value` (with `ToolDefinition::hosted(...)` for provider-hosted tools), `ToolResultValue::{Text, Error}` carry `String`, and `ModelCost` uses typed structs instead of raw JSON maps.
- **Typed open enums, `std::time::Duration`, and enum compaction payloads.** `ServiceTier`, `AnthropicSpeed`, `AspectRatio`, `Resolution`, `SpeechFormat`, `ToolChoiceCapability`, and `ReasoningEffort` replace stringly fields; `CacheHint::ttl`, `CacheOptions::ttl`, `VideoRequest::duration`, and `AiError::retry_after()` / `AiErrorReason::Timeout::timeout` use `std::time::Duration`; `CompactionPart` stores `CompactionContent::{Encrypted(String), Summary(Option<String>)}` so dual/invalid compaction states are unrepresentable.
- **Hoisted HTTP metadata on `AiError` with minimal `AiErrorReason`.** `message`, `http`, `body`, and `code` live once on `AiError` (with direct accessors `http()`, `body()`, `status()`, `code()`, `retry_after()`, `is_retryable()`, `is_rate_limit()`, `is_auth()`, `is_timeout()`), keeping `AiErrorReason` minimal with unit variants where no variant-specific payload exists.
- **Zero-extra-dependency streaming.** All five `*EventStream` types expose inherent `.next().await` (while still implementing `futures_core::Stream`), `EventStream` adds `collect_text()` alongside `collect_response()` and `collect_loop()`, `StreamEvent` provides `as_text_delta()` / `as_reasoning_delta()` / `as_tool_call()` / `as_finish()`, redundant `Client::collect` / `ai::collect` are removed, and event payload structs are re-exported at crate root.
- **Unified `Tool` builder + `ToolHandler` trait.** `Tool::typed::<I>(name, desc)` replaces the split `typed` / `typed_builder` / `typed_decl` constructors with one fluent builder (opt-in `.output_schema::<O>()`, `.execute(...)`, `.execute_with(...)`, `.build()`), `Tool::raw(...)` uses uniform bare method names (`.execute`, `.output_schema`, `.to_model_output`, `.freeform`, `.is_async`), and stateful tools can implement `ToolHandler` via `Tool::from_handler`.
- **`#[non_exhaustive]`, single bare setter names, and transport-level mTLS.** Public event/response/options enums and open config structs carry `#[non_exhaustive]`, duplicate `with_*` setters are removed in favor of bare names, and low-level framing helpers stay `pub(crate)`. Unlike `@opencode/ai`'s `http.tls`, `HttpOptions` omits `tls`; mTLS callers pass a custom `reqwest::Client` (with redirects disabled) to `ReqwestTransport::new(client)`. `RequestEncoding::Zstd` requires the opt-in `zstd` Cargo feature and returns `AiErrorReason::InvalidRequest` when disabled instead of silently sending plain JSON.
- **Consistent `MediaAsset::from_*` constructors and async file I/O.** `MediaAsset::{from_bytes, from_base64, from_url, from_provider_ref, from_data_url, from_file, from_file_sync}` replace polymorphic `make`/`image` (and `try_images`/`try_start`/`try_end`/`try_references`) and `*_only` pairs, `ai::media().file` / `client.media().file` and `MediaAsset::from_file` are async (with explicit `from_file_sync`), and asset I/O methods live on `MediaAsset` (taking `&Client`) and `client.media()` / `ai::media()`.
- **Lean Cargo `default` features.** Cargo `default` enables only `rustls-ring`, `openai`, `anthropic`, `google`, `openai-compatible`, and `catalog`, with opt-in `all-providers`, `all-media`, and `full` bundles plus `doc_cfg` metadata. There is no public `testing` feature or module; test offline with a custom `Transport` (or `Api`) and inspect wire payloads with `Client::compile_request`.
- **Client-level retry configuration.** Retries are configured on `ClientBuilder` (`.retry(RetryOptions)` / `.no_retry()`, defaulting to `max_retries = 2`) rather than overridden per call on `RunOptions` or call builders, and `RetryEvent::delay` uses `std::time::Duration` (with `RetryPolicy::next_delay` returning `Option<Duration>`).

## Shared principles

- **One source of truth.** Keep one canonical definition for data shapes, wire formats, and options rather than duplicating parallel shapes or construction paths.
- **Plain data.** Messages, content parts, `StreamEvent`, `Usage`, `FinishDetails`, and `Model` are plain serializable values.
- **Models come only from providers.** Obtain models through a provider handle (`OpenAi::from_env().model(id)` / `provider.try_model(id)`), not standalone constructors.
- **One error type.** Every failure is an `AiError` carrying a typed `AiErrorReason` variant for that failure kind; add a variant or field rather than a catch-all bag.
- **Raw wire overrides stay on `HttpOptions::body`.** Typed provider options validate against the target wire protocol; arbitrary raw JSON wire overrides use `HttpOptions::body`. Connection, auth, and routing settings belong on provider/HTTP config, not request option payloads.
- **Strict decoders only where intended.** Tolerate unknown provider events, statuses, and enum values by default; keep strict decoders only where `packages/ai` marks them intentionally strict, and never loosen one without asking the owner.

## Rust style

- **Functional core, imperative shell.** Prefer iterator chains (`filter_map`, `map`, `collect`, `fold`) and expression-oriented code over `let mut` accumulator loops. Keep request lowering, protocol state transitions, and wire decoding pure; keep I/O, timers, and locks at the edges. Avoid `Arc<Mutex<...>>` grab-bags where ownership, `Atomic*`, or message passing works.
- **Parse, don't validate.** Decode untrusted input (wire JSON, SSE/event-stream frames, headers, env/credentials, cassette records) once at the boundary into typed structs, enums, newtypes, or `NonZero*` values that make invalid states unrepresentable. Never carry `Option` fields that are required in practice or re-validate already-typed values inside the core.
- **Explicit state machines.** Model lifecycles—SSE/stream decoding, WebSocket sessions and pooling, agent tool loops, media job polling, continuation checkpoints, and retries—as explicit enums or typestate with total `match` transitions. Never encode phase with combinations of `bool` flags and `Option` fields.
- **No `unwrap`/`expect` outside tests.** Propagate errors as `AiError` with a typed `AiErrorReason` (no `Result<_, String>` on public or transport seams), recover poisoned locks via `unwrap_or_else(PoisonError::into_inner)`, build statically valid built-in providers with infallible `ProviderBuilder::build_builtin()`, and keep `#[cfg(test)]` tests verifying static invariants. For provider and model construction, the sole allowed `.expect` outside tests is `Provider::expect_model_for_kind` (and `expect_default_language_model`), which backs statically-guaranteed modality/API selectors on typed built-in provider handles (dynamic `Provider` uses fallible `try_*` methods). Outside provider construction, the only permitted `.expect` calls are one-time process bootstrap `LazyLock`s (`Client::default_http`, `ReqwestTransport::default_client`, and bundled `catalog.rs` `include_str!` data).

## Performance

- **Incremental zero-copy streaming.** Process SSE, AWS event-stream, and WebSocket frames incrementally over `Stream` with back-pressure and no whole-body buffering. Scan byte slices (`&[u8]` / `Bytes::slice`) directly—never copy every chunk via `chunk.to_vec()`, never iterate `str::chars()` on hot byte streams, and never spawn detached background tasks + `mpsc` channels where a pull-based `Stream` works.
- **Minimize hot-path allocations.** Deserialize streaming frames directly from `&str`/`&[u8]` into borrowed structs (`Cow<'a, str>`) instead of materializing and re-cloning `serde_json::Value` trees (parse `Value` only when `include_raw` or an observer needs it). Mutate accumulated text/reasoning in place in a single owner—never clone growing strings per delta. Serialize `Map<String, Value>` directly (`serde_json::to_vec(&body)`) instead of cloning into `Value::Object(body.clone())`. Prefer `RegexSet` over linear `Vec<Regex>` scans, and hand-written byte parsers over regexes for simple ID grammars.
- **Reuse HTTP clients and timers.** Share one `reqwest::Client` (and preconfigured `rustls::ClientConfig`) via `LazyLock` across all TLS feature configurations so HTTP/2 and connection pools are reused. Enforce streaming chunk/total timeouts with one lazily-armed reusable `tokio::time::Sleep` per stream rather than allocating a fresh `tokio::time::timeout` per chunk.
- **Concurrency & binary footprint.** Never hold a lock across `.await` on hot paths. Gate provider/protocol code cleanly behind Cargo features so unused providers stay out of binaries, and benchmark changes with `cargo bench -p opencode-ai-bench`.

## Cassettes and tests

- **Single cassette store.** Cassettes live only in `packages/ai/test/fixtures/recordings/`. Replay them exactly and in place; never copy, edit, or re-record a cassette for one side only.
- **Never loosen matching.** If a cassette fails to match in Rust, fix the Rust code rather than loosening the matcher. Any cassette change means both libraries' tests must pass.
- **Property tests (`tear-pbt`).** `crates/opencode-ai/src/property_tests.rs` and `crates/opencode-ai/tests/protocol_properties.rs` use `tear-pbt` to verify arbitrary chunk-boundary rechunking invariance across every streaming protocol decoder, SSE/event-stream framing, and data URL parsing. They run automatically with `cargo test --locked --workspace --all-features`.
- **Differential cassette parity.** Run `bun script/diff-cassettes.ts` from `packages/ai-rs` (with `packages/ai` deps installed) to replay all shared cassettes offline through both `@opencode/ai` and `opencode-ai` and compare normalized decoded outputs, usage, finish details, and errors.
- **Run both test suites.** Before finishing a change in either library, run `cargo test` and `cargo test --examples` in `packages/ai-rs` and `bun test` in `packages/ai`. Keep `cargo fmt --check`, `cargo clippy --locked --workspace --all-targets --all-features -- -D warnings`, and `RUSTDOCFLAGS='-D warnings' cargo doc --locked -p opencode-ai --all-features --no-deps` clean in `packages/ai-rs`.

## Fuzzing

Fuzz targets live in `packages/ai-rs/fuzz` (excluded from the workspace build and CI) and exercise the SSE decoder, AWS event-stream decoder, every streaming protocol decoder, WebSocket frame handling, and data URL parsing. Require `cargo-fuzz` and a nightly toolchain (`rustup toolchain install nightly && cargo install cargo-fuzz`).

```bash
# From packages/ai-rs:
cargo run --manifest-path fuzz/Cargo.toml --example seed-corpus  # seed corpora read-only from cassettes
cargo +nightly fuzz list                                         # list all fuzz targets
cargo +nightly fuzz run sse_decoder -- -max_total_time=120       # run one target for 2 minutes
```

## Releasing

`opencode-ai` publishes to crates.io via GitHub Actions trusted publishing (OIDC) in `.github/workflows/release-ai-rs.yml` (never run `cargo publish` directly from a workstation):

```bash
# Rehearsal: runs fmt, clippy, tests, examples, rustdoc, and `cargo publish --dry-run`.
gh workflow run release-ai-rs.yml --ref dev -f version=0.1.0

# Publish to crates.io via crates.io trusted publishing (OIDC) in the `release` environment.
gh workflow run release-ai-rs.yml --ref dev -f version=0.1.0 -f publish=true
```

The `version` input must match `packages/ai-rs/Cargo.toml` (`workspace.package.version`), and publishes only run on `refs/heads/dev` after the full verification job passes.
