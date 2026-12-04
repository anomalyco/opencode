# opencode-ai

The Rust port of `@opencode/ai` (`packages/ai`). Work in progress: this crate has the core data types so far.

The types mirror the JSON that the TypeScript package encodes: camelCase fields, events tagged by `type`, messages
by `role` and error reasons by `_tag`. Optional fields are omitted when unset, and `null` decodes as unset, as
the TypeScript JSON codec writes it.

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`tests/fixtures/ts` holds JSON encoded by the TypeScript package: messages and tools from `ai.request`, and the
events and folded result of replaying cassettes from `packages/ai/test/fixtures/recordings` through `AI.stream`.
They are a stopgap until `packages/ai/conformance` is generated; don't edit them by hand.
