# AI Rust Package Guide

`@opencode/ai` (`packages/ai`) and `opencode-ai` (`packages/ai-rs`) must stay in sync at all times. See `packages/ai/AGENTS.md` for the TypeScript side and full shared details.

## Sync with `@opencode/ai` (`packages/ai`)

- **Ship changes together.** Any change to public API, behavior, wire format, defaults, error reasons, options, providers, or models ships with the matching change in `packages/ai`: in the same PR, or in a linked follow-up PR opened at the same time when the change is large. Never let them drift.
- **Idiomatic per language, same behavior.** Use idiomatic Rust (async and builders) where TypeScript uses Promise/Effect, while keeping the same capabilities, names where sensible, and behavior.
- **Mirrored examples.** Examples mirror each other (`packages/ai-rs/crates/opencode-ai/examples/<topic>_<name>.rs` ↔ `packages/ai/examples/<topic>/<name>.ts`) with the same `#region` ids and the same cassettes. Because `packages/ai-rs` is a virtual workspace, examples live flat inside `crates/opencode-ai/examples/` so Cargo auto-discovers them with no `[[example]]` entries and parallel PRs do not conflict on `Cargo.toml`. Each example file carries its own `#[cfg(test)]` cassette test, run in CI by `cargo test --examples` against the same cassette as the TS example.

## Shared principles

- **One source of truth.** Keep one canonical definition for data shapes, wire formats, and options rather than duplicating parallel shapes or construction paths.
- **Plain data.** Messages, content parts, `StreamEvent`, `Usage`, `FinishDetails`, and `Model` are plain serializable values.
- **Models come only from providers.** Obtain models through a provider (`provider.model(id)` / `provider.model_with(id, definition)`), not standalone constructors.
- **One error type.** Every failure is an `AiError` carrying a typed `AiErrorReason` variant for that failure kind; add a variant or field rather than a catch-all bag.
- **Unknown `native` options pass through.** Every API maps its typed `native` keys and forwards unknown keys as written; never drop or reject an unknown `native` option. Connection, auth, and routing settings must never reach `native`.
- **Strict decoders only where intended.** Tolerate unknown provider events, statuses, and enum values by default; keep strict decoders only where `packages/ai` marks them intentionally strict, and never loosen one without asking the owner.

## Rust style

- **Functional core, imperative shell.** Prefer iterator chains (`filter_map`, `map`, `collect`, `fold`) and expression-oriented code over `let mut` accumulator loops. Keep request lowering, protocol state transitions, and wire decoding pure; keep I/O, timers, and locks at the edges. Avoid `Arc<Mutex<...>>` grab-bags where ownership, `Atomic*`, or message passing works.
- **Parse, don't validate.** Decode untrusted input (wire JSON, SSE/event-stream frames, headers, env/credentials, cassette records) once at the boundary into typed structs, enums, newtypes, or `NonZero*` values that make invalid states unrepresentable. Never carry `Option` fields that are required in practice or re-validate already-typed values inside the core.
- **Explicit state machines.** Model lifecycles—SSE/stream decoding, WebSocket sessions and pooling, agent tool loops, media job polling, continuation checkpoints, and retries—as explicit enums or typestate with total `match` transitions. Never encode phase with combinations of `bool` flags and `Option` fields.
- **No `unwrap`/`expect` outside tests.** Propagate errors as `AiError` with a typed `AiErrorReason` (no `Result<_, String>` on public or transport seams), recover poisoned locks via `unwrap_or_else(PoisonError::into_inner)`, build statically valid built-in providers with infallible `ProviderBuilder::build_builtin()`, and keep `#[cfg(test)]` tests verifying static invariants. For provider and model construction, the sole allowed `.expect` outside tests is `Provider::expect_model_for_kind`, which backs modality shorthands (`Provider::{model,image,video,speech,transcription,embedding,decision}`) and built-in provider API selectors while keeping `Provider` non-generic to match `@opencode/ai`. Outside provider construction, the only permitted `.expect` calls are one-time process bootstrap `LazyLock`s (`Client::default_http`, `ReqwestTransport::default_client`, and bundled `catalog.rs` `include_str!` data).

## Performance

- **Incremental zero-copy streaming.** Process SSE, AWS event-stream, and WebSocket frames incrementally over `Stream` with back-pressure and no whole-body buffering. Scan byte slices (`&[u8]` / `Bytes::slice`) directly—never copy every chunk via `chunk.to_vec()`, never iterate `str::chars()` on hot byte streams, and never spawn detached background tasks + `mpsc` channels where a pull-based `Stream` works.
- **Minimize hot-path allocations.** Deserialize streaming frames directly from `&str`/`&[u8]` into borrowed structs (`Cow<'a, str>`) instead of materializing and re-cloning `serde_json::Value` trees (parse `Value` only when `include_raw` or an observer needs it). Mutate accumulated text/reasoning in place in a single owner—never clone growing strings per delta. Serialize `Map<String, Value>` directly (`serde_json::to_vec(&body)`) instead of cloning into `Value::Object(body.clone())`. Prefer `RegexSet` over linear `Vec<Regex>` scans, and hand-written byte parsers over regexes for simple ID grammars.
- **Reuse HTTP clients and timers.** Share one `reqwest::Client` (and preconfigured `rustls::ClientConfig`) via `LazyLock` across all TLS feature configurations so HTTP/2 and connection pools are reused. Enforce streaming chunk/total timeouts with one lazily-armed reusable `tokio::time::Sleep` per stream rather than allocating a fresh `tokio::time::timeout` per chunk.
- **Concurrency & binary footprint.** Never hold a lock across `.await` on hot paths. Gate provider/protocol code cleanly behind Cargo features so unused providers stay out of binaries, and benchmark changes with `cargo bench -p opencode-ai-bench`.

## Cassettes and tests

- **Single cassette store.** Cassettes live only in `packages/ai/test/fixtures/recordings/`. Replay them exactly and in place; never copy, edit, or re-record a cassette for one side only.
- **Never loosen matching.** If a cassette fails to match in Rust, fix the Rust code rather than loosening the matcher. Any cassette change means both libraries' tests must pass.
- **Run both test suites.** Before finishing a change in either library, run `cargo test` and `cargo test --examples` in `packages/ai-rs` and `bun test` in `packages/ai`. Keep `cargo fmt --check` and `cargo clippy --locked --workspace --all-targets --all-features -- -D warnings` clean in `packages/ai-rs`.

## Fuzzing

Fuzz targets live in `packages/ai-rs/fuzz` (excluded from the workspace build and CI) and exercise the SSE decoder, AWS event-stream decoder, every streaming protocol decoder, WebSocket frame handling, and data URL parsing. Require `cargo-fuzz` and a nightly toolchain (`rustup toolchain install nightly && cargo install cargo-fuzz`).

```bash
# From packages/ai-rs:
cargo run --manifest-path fuzz/Cargo.toml --example seed-corpus  # seed corpora read-only from cassettes
cargo +nightly fuzz list                                         # list all fuzz targets
cargo +nightly fuzz run sse_decoder -- -max_total_time=120       # run one target for 2 minutes
```
