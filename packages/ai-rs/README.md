# `opencode-ai` (`packages/ai-rs`)

Rust port of [`@opencode/ai`](../ai) — plain-data, multi-provider AI SDK with strict cassette conformance against `packages/ai/test/fixtures/recordings/`.

## Checks

```bash
cd packages/ai-rs
cargo fmt --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-features --no-fail-fast
cargo test --locked --workspace --all-features --examples --no-fail-fast
```