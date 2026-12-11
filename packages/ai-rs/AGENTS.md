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

## Cassettes and tests

- **Single cassette store.** Cassettes live only in `packages/ai/test/fixtures/recordings/`. Replay them exactly and in place; never copy, edit, or re-record a cassette for one side only.
- **Never loosen matching.** If a cassette fails to match in Rust, fix the Rust code rather than loosening the matcher. Any cassette change means both libraries' tests must pass.
- **Run both test suites.** Before finishing a change in either library, run `cargo test` and `cargo test --examples` in `packages/ai-rs` and `bun test` in `packages/ai`. Keep `cargo fmt --check` and `cargo clippy --locked --workspace --all-targets --all-features -- -D warnings` clean in `packages/ai-rs`.
