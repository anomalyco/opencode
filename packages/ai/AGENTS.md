# AI Package Guide

## Sync with `opencode-ai` (`packages/ai-rs`)

`@opencode/ai` (`packages/ai`) and `opencode-ai` (`packages/ai-rs`) must stay in sync at all times. See `packages/ai-rs/AGENTS.md` for the Rust side.

- **Ship changes together.** Any change to capabilities, wire behavior, defaults, error classification, options, providers, or models ships with the matching change in `packages/ai-rs`: in the same PR, or in a linked follow-up PR opened at the same time when the change is large. Never let them drift.
- **Idiomatic per language, same capabilities & wire behavior.** Both libraries keep the same capabilities, wire behavior, and cassettes, while Rust uses Rust-idiomatic public API shapes rather than mirroring TypeScript literally. Intentional Rust API divergences are tracked in `packages/ai-rs/AGENTS.md` under **Divergences from `@opencode/ai`**.
- **Shared cassettes.** Cassettes live only in `packages/ai/test/fixtures/recordings/`. Both libraries replay them exactly and in place; never copy, edit, or re-record a cassette for one side only. A cassette change means both test suites must pass. Rust never loosens matching to fit; fix the code.
- **Mirrored examples.** Examples mirror each other (`packages/ai/examples/<topic>/<name>.ts` ↔ `packages/ai-rs/crates/opencode-ai/examples/<topic>_<name>.rs`) with the same `#region` ids and the same cassettes. Rust examples are flat so Cargo auto-discovers them with no `[[example]]` entries, and each carries its own `#[cfg(test)]` cassette test run by `cargo test --examples` in CI.
- **Run both test suites.** Before finishing a change in either library, run `bun test` in `packages/ai` and `cargo test` (plus `cargo test --examples`) in `packages/ai-rs`.

## Principles

- **Forward compatibility.** Providers ship new models, options, and values constantly. Accept unknown pass-through values (`Known | (string & {})` for string options); use closed literals only when OpenCode branches on the value.
- **Unknown `native` keys pass through.** Every API, language and media, maps the `native` keys it types and sends every other key as written. A language protocol lists its typed keys in `nativeKeys` (wrappers add the keys they read) and `Protocol.withNative` merges the rest under the body it built; don't drop or reject an unknown key. When a provider adds an option worth keeping, add it to the API's options type so it gets its wire name. `http.body` stays for raw edits to the final body. Settings that aren't provider options (connection, auth, routing) must never reach `native`: take them out where the provider reads them, and Core keeps its own settings out too.
- **Tolerate unknowns.** Unknown provider events, statuses, and enum values must not fail a request; ignore them or pass them through. Fail only on errors in the provider's documented shape, malformed known types, or a missing terminal event.
  - **Exception:** some response literals are strict on purpose: `MessagePhase` (`"commentary" | "final_answer"`) in `src/protocols/open-responses.ts` and `src/protocols/utils/responses-compaction.ts`, and Gemini's response content `role` (`"user" | "model"`) in `src/protocols/gemini.ts`. Do not loosen a decoder marked `Intentionally strict` without asking the owner.
- **One canonical model.** The Schema classes in `src/schema/` are the data model. Do not add a parallel shape or a second construction path.
- **Models come from providers.** A model is the plain `Model<K>` record (`LanguageModel`, `ImageModel`, … are its per-kind aliases), and the only way to get one is a provider: `Provider.make({ id, apis })(settings).model(id)` (or the kind's accessor), or a package path's `model` export. Don't export a `make`, `update` or other builder for a model kind; change a model with a spread. Tests build ad hoc language models with `languageModel(...)` from `test/lib/model.ts`, which goes through `Provider.make`.
- **Keep the language names.** The text kind is `language` and its model is `LanguageModel`; don't rename them to `text`, `chat` or `llm`.
- **One error.** Every failure is an `AIError` whose `reason` is one tagged class per failure kind, carrying that kind's fields. Add a reason or a field on one; don't add a catch-all `details` bag. Keep `test/error-reason.types.ts` passing.
- **Independent of Session.** Auth, permissions, plugins, and orchestration belong in Core. `ai.stream`/`ai.generate` run exactly one model call.
- **Package paths follow the provider modules.** Each file in `src/providers/` is a package path; `bun script/providers.ts` writes `package.json` exports, `src/providers.ts` and every entry file that doesn't start with a comment from the modules and the APIs they serve. Don't edit those by hand; `test/package-paths.test.ts` (`bun script/providers.ts --check`) fails when they disagree. When adding, removing, or renaming a provider entry point, also run `bun run --cwd packages/core script/provider-packages.ts` to regenerate Core's committed `packages/core/src/provider-packages.generated.ts`.
- **Reuse protocols.** Providers reuse a protocol module's `api` (with `api.with(...)` for what one host changes) instead of cloning it.
- **One API, two runtimes.** `ai` from `@opencode/ai` and `ai` from `@opencode/ai/effect` have the same namespaces and operations, with the same names, overloads, input and options (plus `RunOptions`, `signal` and a fetch-typed `middleware` in place of the Effect `http` middleware, on the Promise side); keep `test/promise-parity.types.ts` passing. Times are a `Duration.Input` in the Effect API and milliseconds in the Promise API. What the Promise-facing entry points (`@opencode/ai`, `@opencode/ai/apis`, `@opencode/ai/providers`, `@opencode/ai/providers/*`) take and return names no Effect type; keep `test/promise-surface.types.ts`, `script/promise-surface.ts`, and `test/promise-surface.test.ts` passing.
- **One way to hook HTTP.** Every request goes through `RequestExecutor`, which applies client middleware (`AI.layerMiddleware`, Promise `AI.make({ middleware })`) and the caller's scoped middleware (`AI.withMiddleware`, Promise `{ middleware }`). Don't add a per-method hook option or send HTTP any other way. A `url` asset downloads with its own `middleware`, which a route sets only for URLs on the provider's origin. A custom API from `Api.make` sends with the `HttpClient` (Effect) or `fetch` (Promise) it is given, which go through the executor too. Types already require every route to send through the executor it is given, and lint rejects `fetch` and the `HttpClient` import outside `route/executor.ts`. Keep `test/http-hooks.test.ts` passing; it lists every Promise method.

## Code style

- Use `HttpClient`, `Stream`, and Schema codecs instead of `fetch`, async generators, and `JSON.parse`/`JSON.stringify`.
- `return yield* new MyError(...)` instead of `Effect.fail(...)`; `Effect.void` instead of `Effect.succeed(undefined)`.
- Only the Promise entry (`src/index.ts` and the `src/promise-*.ts` and `src/fetch-middleware.ts` modules it builds on) may use Promises. Its `Media` takes fetch-typed `middleware` and has no Effect-returning functions; keep `test/promise-media.types.ts` passing.

## Tests

- Use `testEffect(...)` from `test/lib/effect.ts` for tests that need Effect layers.
- Provider tests replay cassettes: recorded HTTP exchanges stored as JSON in `test/fixtures/recordings/`, one file per scenario. Replay is the default and needs no API keys.
- To record, unset `CI` and run with `RECORD=true` plus the provider's API key. Re-record only the cassette you are changing; recordings contain volatile IDs that create noisy diffs. Verify both `bun test` (in `packages/ai`) and `cargo test` (in `packages/ai-rs`) pass against the updated cassette.
