# Examples

Small runnable programs for every public API of `@opencode/ai`, with the Promise version (`<name>.ts`) next to the
Effect version (`<name>.effect.ts`) wherever the API exists on both entry points. They import only public paths
(`@opencode/ai`, `@opencode/ai/effect`, `@opencode/ai/providers`, `@opencode/ai/apis`, `@opencode/ai/testing`).

| Topic                    | Examples                                                                                                                                                                             |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| [basics](basics)         | `text`, `generate`, `stream` and `collect`, conversations, finish reasons, raw events, the message model                                                                             |
| [tools](tools)           | `ai.loop`, tool calls you run yourself, Zod / Valibot / JSON Schema tools, freeform tools, async tools                                                                               |
| [media](media)           | images (and previews, and jobs), speech, transcription (and jobs), video (polled, streamed, jobs), embeddings, decisions, `Media` inputs and asset helpers, media `request` builders |
| [providers](providers)   | built-in providers and package paths, every provider and wire API, `Provider.make`, custom `Api.make`                                                                                |
| [errors](errors)         | the `reason` union, `isRetryable`, `retryAfterMs` and retries, incomplete answers                                                                                                    |
| [http](http)             | client and per-call middleware, timeouts in milliseconds and `Duration`s, `native` options, `http` overlays                                                                          |
| [websocket](websocket)   | a WebSocket pool with `closeIdleAfter` behind `AI.make({ webSocket })` / `WebSocket.Service`                                                                                         |
| [compaction](compaction) | `ai.compact` with the endpoint and the streamed checkpoint                                                                                                                           |
| [testing](testing)       | `TestLLM`, `TestAI` and `compileRequest`; a fake `fetch` for the Promise API                                                                                                         |

[`tutorial.ts`](tutorial.ts) is a longer walkthrough of the Effect API (`bun examples/tutorial.ts <example>`).

## Running

Each file runs on its own with the provider's key in the environment:

```sh
OPENAI_API_KEY=... bun examples/basics/text.ts
OPENAI_API_KEY=... bun examples/basics/text.effect.ts
```

## How they run in tests

[`test/examples.test.ts`](../test/examples.test.ts) runs every example offline against recorded HTTP and WebSocket
traffic in `test/fixtures/recordings/examples/<topic>/<name>.json`. The examples take their transport from one place:

- A Promise example exports `main(fetch?)` and builds its client with `const ai = AI.make({ fetch })`. With no
  argument that is the default `ai`; the test passes a `fetch` that answers from the cassette. The WebSocket example
  also takes a `connector`.
- An Effect example exports `program`, which needs `AI.Service`, and runs it with `AI.layerFetch` when started
  directly. The test provides `AI.layerWith(<recorded HttpClient>)` instead. An example that builds its own services
  exports `layer(base)` too.

The Promise and Effect versions of an example share one cassette, so they must send the same requests. Without a
cassette, and outside CI, the test records one live with the key from the environment. Media and transcription jobs
replay copies of `xai-video` and `assemblyai-transcription` recordings with the running polls dropped, so replay never
waits between polls; `errors/retry` starts with a hand-written 429.

## Snippets for docs

Mark the part of an example docs should show with `// #region <id>` and `// #endregion`; regions with the same id in
one file join, so a snippet can include the imports. Then:

- `bun script/examples.ts snippets` prints every region as JSON, keyed `<topic>/<file>#<id>` with its file and code,
  for the docs site to read.
- A block in `README.md` preceded by `<!-- example: <topic>/<file>#<id> -->` is that region;
  `bun script/examples.ts readme` refreshes them and the test fails when one is stale.

## Parity with `opencode-ai` (Rust)

Every Promise example here has a Rust twin in `packages/ai-rs/crates/opencode-ai/examples/<topic>_<name>.rs` with the
same `#region` ids and shared cassettes. Intentional differences:

- **TypeScript-only:** `testing/test-ai.effect.ts`, `testing/test-llm.effect.ts` (Effect-only test doubles), and
  `tutorial.ts` (interactive Effect walkthrough).
- **Rust-only:** 14 provider-focused examples (`providers_alibaba.rs`, `providers_amazon_bedrock.rs`,
  `providers_anthropic.rs`, `providers_anthropic_cache.rs`, `providers_anthropic_compatible.rs`,
  `providers_anthropic_pdf.rs`, `providers_azure.rs`, `providers_google.rs`, `providers_google_vertex.rs`,
  `providers_meta.rs`, `providers_minimax.rs`, `providers_moonshot.rs`, `providers_tier1_fleet.rs`, and
  `providers_zai.rs`) demonstrating typed Rust provider handles and per-provider option structs.

## Every export

Generated by `bun script/examples.ts audit` from the runtime exports of each public entry point and the methods of each
`ai`; type-only exports aren't listed. `bun script/examples.ts unused` prints the ones no example uses.

<!-- prettier-ignore-start -->
<!-- audit -->
| Export | Entry points | Promise examples | Effect examples | Coverage |
| --- | --- | --- | --- | --- |
| `AI` | `@opencode/ai` `@opencode/ai/effect` | [basics/conversation](basics/conversation.ts), [basics/generate](basics/generate.ts), [basics/outcomes](basics/outcomes.ts) and 36 more | [basics/conversation](basics/conversation.effect.ts), [basics/generate](basics/generate.effect.ts), [basics/messages](basics/messages.effect.ts) and 37 more | both |
| `AIError` | `@opencode/ai` `@opencode/ai/effect` | [errors/incomplete](errors/incomplete.ts), [errors/reasons](errors/reasons.ts), [errors/retry](errors/retry.ts) and 3 more | [providers/custom-api](providers/custom-api.effect.ts), [testing/test-llm](testing/test-llm.effect.ts) | both |
| `Api` | `@opencode/ai` `@opencode/ai/effect` | [providers/custom-api](providers/custom-api.ts) | [providers/custom-api](providers/custom-api.effect.ts) | both |
| `CompactionPart` | `@opencode/ai` `@opencode/ai/effect` | [basics/messages](basics/messages.ts) | [basics/messages](basics/messages.effect.ts) | both |
| `EffortPart` | `@opencode/ai` `@opencode/ai/effect` | [basics/messages](basics/messages.ts) | [basics/messages](basics/messages.effect.ts) | both |
| `Media` | `@opencode/ai` `@opencode/ai/effect` | [media/inputs](media/inputs.ts) | [media/inputs](media/inputs.effect.ts), [testing/test-ai](testing/test-ai.effect.ts) | both |
| `MediaPart` | `@opencode/ai` `@opencode/ai/effect` | — | — | not covered |
| `Message` | `@opencode/ai` `@opencode/ai/effect` | [basics/conversation](basics/conversation.ts), [basics/generate](basics/generate.ts), [basics/messages](basics/messages.ts) and 8 more | [basics/conversation](basics/conversation.effect.ts), [basics/generate](basics/generate.effect.ts), [basics/messages](basics/messages.effect.ts) and 9 more | both |
| `ModelID` | `@opencode/ai` `@opencode/ai/effect` | [basics/messages](basics/messages.ts) | [basics/messages](basics/messages.effect.ts) | both |
| `Provider` | `@opencode/ai` `@opencode/ai/effect` | [providers/catalog](providers/catalog.ts), [providers/custom-api](providers/custom-api.ts), [providers/provider-make](providers/provider-make.ts) | [providers/catalog](providers/catalog.effect.ts), [providers/custom-api](providers/custom-api.effect.ts), [providers/provider-make](providers/provider-make.effect.ts) | both |
| `ProviderID` | `@opencode/ai` `@opencode/ai/effect` | — | [basics/messages](basics/messages.effect.ts) | Effect only |
| `ReasoningEfforts` | `@opencode/ai` `@opencode/ai/effect` | [basics/messages](basics/messages.ts) | [basics/messages](basics/messages.effect.ts) | both |
| `ReasoningPart` | `@opencode/ai` `@opencode/ai/effect` | [basics/messages](basics/messages.ts) | [basics/messages](basics/messages.effect.ts) | both |
| `Secret` | `@opencode/ai` `@opencode/ai/effect` | [providers/built-in](providers/built-in.ts) | [providers/built-in](providers/built-in.effect.ts) | both |
| `StreamEvent` | `@opencode/ai` `@opencode/ai/effect` | [providers/custom-api](providers/custom-api.ts) | [providers/custom-api](providers/custom-api.effect.ts), [testing/test-llm](testing/test-llm.effect.ts) | both |
| `SystemPart` | `@opencode/ai` `@opencode/ai/effect` | [basics/messages](basics/messages.ts) | [basics/messages](basics/messages.effect.ts) | both |
| `TextPart` | `@opencode/ai` `@opencode/ai/effect` | [basics/messages](basics/messages.ts) | [basics/messages](basics/messages.effect.ts) | both |
| `ToolCallPart` | `@opencode/ai` `@opencode/ai/effect` | [basics/messages](basics/messages.ts) | [basics/messages](basics/messages.effect.ts) | both |
| `ToolDefinition` | `@opencode/ai` `@opencode/ai/effect` | [basics/messages](basics/messages.ts) | [basics/messages](basics/messages.effect.ts) | both |
| `ToolEntry` | `@opencode/ai` `@opencode/ai/effect` | — | — | not covered |
| `ToolNamespace` | `@opencode/ai` `@opencode/ai/effect` | — | — | not covered |
| `ToolResultPart` | `@opencode/ai` `@opencode/ai/effect` | [basics/messages](basics/messages.ts) | [basics/messages](basics/messages.effect.ts) | both |
| `ToolResultValue` | `@opencode/ai` `@opencode/ai/effect` | — | — | not covered |
| `WebSocket` | `@opencode/ai` `@opencode/ai/effect` | [websocket/pool](websocket/pool.ts) | [websocket/pool](websocket/pool.effect.ts) | both |
| `ai` | `@opencode/ai` `@opencode/ai/effect` | [basics/messages](basics/messages.ts), [basics/stream](basics/stream.ts), [basics/text](basics/text.ts) and 7 more | [basics/conversation](basics/conversation.effect.ts), [basics/generate](basics/generate.effect.ts), [basics/messages](basics/messages.effect.ts) and 38 more | both |
| `isContextOverflow` | `@opencode/ai` `@opencode/ai/effect` | [errors/reasons](errors/reasons.ts) | [errors/reasons](errors/reasons.effect.ts) | both |
| `isRetryable` | `@opencode/ai` `@opencode/ai/effect` | [errors/reasons](errors/reasons.ts) | [errors/reasons](errors/reasons.effect.ts) | both |
| `tool` | `@opencode/ai` `@opencode/ai/effect` | [tools/async-tools](tools/async-tools.ts), [tools/bash-agent](tools/bash-agent.ts), [tools/freeform](tools/freeform.ts) and 3 more | [testing/test-llm](testing/test-llm.effect.ts), [tools/async-tools](tools/async-tools.effect.ts), [tools/bash-agent](tools/bash-agent.effect.ts) and 4 more | both |
| `ai.bytes` | `@opencode/ai` `@opencode/ai/effect` | [media/google-interactions-image](media/google-interactions-image.ts), [media/image](media/image.ts), [media/inputs](media/inputs.ts) and 1 more | [media/google-interactions-image](media/google-interactions-image.effect.ts), [media/image](media/image.effect.ts), [media/inputs](media/inputs.effect.ts) and 1 more | both |
| `ai.base64` | `@opencode/ai` `@opencode/ai/effect` | [media/inputs](media/inputs.ts) | [media/inputs](media/inputs.effect.ts) | both |
| `ai.dataUrl` | `@opencode/ai` `@opencode/ai/effect` | [media/inputs](media/inputs.ts) | [media/inputs](media/inputs.effect.ts) | both |
| `ai.chunks` | `@opencode/ai` `@opencode/ai/effect` | [media/inputs](media/inputs.ts) | [media/inputs](media/inputs.effect.ts) | both |
| `ai.materialize` | `@opencode/ai` `@opencode/ai/effect` | [media/inputs](media/inputs.ts), [media/video](media/video.ts) | [media/inputs](media/inputs.effect.ts), [media/video](media/video.effect.ts) | both |
| `ai.file` | `@opencode/ai` `@opencode/ai/effect` | [media/decisions](media/decisions.ts), [media/inputs](media/inputs.ts), [media/transcription-jobs](media/transcription-jobs.ts) and 1 more | [media/decisions](media/decisions.effect.ts), [media/inputs](media/inputs.effect.ts), [media/transcription-jobs](media/transcription-jobs.effect.ts) and 1 more | both |
| `ai.write` | `@opencode/ai` `@opencode/ai/effect` | [media/image](media/image.ts), [media/inputs](media/inputs.ts), [media/speech](media/speech.ts) and 1 more | [media/inputs](media/inputs.effect.ts) | both |
| `ai.request` | `@opencode/ai` `@opencode/ai/effect` | [basics/conversation](basics/conversation.ts), [basics/messages](basics/messages.ts), [basics/stream](basics/stream.ts) and 3 more | [basics/conversation](basics/conversation.effect.ts), [basics/messages](basics/messages.effect.ts), [basics/stream](basics/stream.effect.ts) and 4 more | both |
| `ai.generate` | `@opencode/ai` `@opencode/ai/effect` | [basics/conversation](basics/conversation.ts), [basics/generate](basics/generate.ts), [basics/outcomes](basics/outcomes.ts) and 6 more | [basics/conversation](basics/conversation.effect.ts), [basics/generate](basics/generate.effect.ts), [basics/outcomes](basics/outcomes.effect.ts) and 7 more | both |
| `ai.text` | `@opencode/ai` `@opencode/ai/effect` | [basics/text](basics/text.ts), [errors/incomplete](errors/incomplete.ts), [errors/reasons](errors/reasons.ts) and 9 more | [basics/text](basics/text.effect.ts), [errors/incomplete](errors/incomplete.effect.ts), [errors/reasons](errors/reasons.effect.ts) and 9 more | both |
| `ai.stream` | `@opencode/ai` `@opencode/ai/effect` | [basics/raw-events](basics/raw-events.ts), [basics/stream](basics/stream.ts) | [basics/raw-events](basics/raw-events.effect.ts), [basics/stream](basics/stream.effect.ts) | both |
| `ai.loop` | `@opencode/ai` `@opencode/ai/effect` | [tools/bash-agent](tools/bash-agent.ts), [tools/loop](tools/loop.ts), [tools/schemas](tools/schemas.ts) | [testing/test-llm](testing/test-llm.effect.ts), [tools/bash-agent](tools/bash-agent.effect.ts), [tools/loop](tools/loop.effect.ts) and 1 more | both |
| `ai.collect` | `@opencode/ai` `@opencode/ai/effect` | [basics/stream](basics/stream.ts), [tools/loop](tools/loop.ts), [tools/schemas](tools/schemas.ts) | [basics/stream](basics/stream.effect.ts), [testing/test-llm](testing/test-llm.effect.ts), [tools/bash-agent](tools/bash-agent.effect.ts) and 2 more | both |
| `ai.compact` | `@opencode/ai` `@opencode/ai/effect` | [compaction/checkpoint](compaction/checkpoint.ts), [compaction/endpoint](compaction/endpoint.ts) | [compaction/checkpoint](compaction/checkpoint.effect.ts), [compaction/endpoint](compaction/endpoint.effect.ts) | both |
| `ai.canCompact` | `@opencode/ai` `@opencode/ai/effect` | [compaction/endpoint](compaction/endpoint.ts) | [compaction/checkpoint](compaction/checkpoint.effect.ts) | both |
| `ai.image.request` | `@opencode/ai` `@opencode/ai/effect` | [media/requests](media/requests.ts) | [media/requests](media/requests.effect.ts) | both |
| `ai.image.generate` | `@opencode/ai` `@opencode/ai/effect` | [media/google-interactions-image](media/google-interactions-image.ts), [media/image](media/image.ts) | [media/google-interactions-image](media/google-interactions-image.effect.ts), [media/image](media/image.effect.ts), [testing/test-ai](testing/test-ai.effect.ts) | both |
| `ai.image.stream` | `@opencode/ai` `@opencode/ai/effect` | [media/image-stream](media/image-stream.ts) | [media/image-stream](media/image-stream.effect.ts) | both |
| `ai.image.start` | `@opencode/ai` `@opencode/ai/effect` | [media/image-jobs](media/image-jobs.ts) | [media/image-jobs](media/image-jobs.effect.ts) | both |
| `ai.image.status` | `@opencode/ai` `@opencode/ai/effect` | [media/image-jobs](media/image-jobs.ts) | [media/image-jobs](media/image-jobs.effect.ts) | both |
| `ai.image.result` | `@opencode/ai` `@opencode/ai/effect` | [media/image-jobs](media/image-jobs.ts) | [media/image-jobs](media/image-jobs.effect.ts) | both |
| `ai.image.cancel` | `@opencode/ai` `@opencode/ai/effect` | [media/image-jobs](media/image-jobs.ts) | [media/image-jobs](media/image-jobs.effect.ts) | both |
| `ai.decision.request` | `@opencode/ai` `@opencode/ai/effect` | [media/requests](media/requests.ts) | [media/requests](media/requests.effect.ts) | both |
| `ai.decision.generate` | `@opencode/ai` `@opencode/ai/effect` | [media/decisions](media/decisions.ts) | [media/decisions](media/decisions.effect.ts) | both |
| `ai.embedding.request` | `@opencode/ai` `@opencode/ai/effect` | [media/requests](media/requests.ts) | [media/requests](media/requests.effect.ts) | both |
| `ai.embedding.generate` | `@opencode/ai` `@opencode/ai/effect` | [media/embeddings](media/embeddings.ts) | [media/embeddings](media/embeddings.effect.ts) | both |
| `ai.video.request` | `@opencode/ai` `@opencode/ai/effect` | [media/requests](media/requests.ts) | [media/requests](media/requests.effect.ts) | both |
| `ai.video.generate` | `@opencode/ai` `@opencode/ai/effect` | [media/video](media/video.ts) | [media/video](media/video.effect.ts) | both |
| `ai.video.stream` | `@opencode/ai` `@opencode/ai/effect` | [media/video-stream](media/video-stream.ts) | [media/video-stream](media/video-stream.effect.ts) | both |
| `ai.video.start` | `@opencode/ai` `@opencode/ai/effect` | [media/video-jobs](media/video-jobs.ts) | [media/video-jobs](media/video-jobs.effect.ts) | both |
| `ai.video.status` | `@opencode/ai` `@opencode/ai/effect` | [media/video-jobs](media/video-jobs.ts) | [media/video-jobs](media/video-jobs.effect.ts) | both |
| `ai.video.result` | `@opencode/ai` `@opencode/ai/effect` | [media/video-jobs](media/video-jobs.ts) | [media/video-jobs](media/video-jobs.effect.ts) | both |
| `ai.video.cancel` | `@opencode/ai` `@opencode/ai/effect` | [media/video-jobs](media/video-jobs.ts) | [media/video-jobs](media/video-jobs.effect.ts) | both |
| `ai.speech.request` | `@opencode/ai` `@opencode/ai/effect` | [media/requests](media/requests.ts) | [media/requests](media/requests.effect.ts) | both |
| `ai.speech.generate` | `@opencode/ai` `@opencode/ai/effect` | [media/speech](media/speech.ts) | [media/speech](media/speech.effect.ts) | both |
| `ai.speech.stream` | `@opencode/ai` `@opencode/ai/effect` | [media/speech](media/speech.ts) | [media/speech](media/speech.effect.ts) | both |
| `ai.transcription.request` | `@opencode/ai` `@opencode/ai/effect` | [media/requests](media/requests.ts) | [media/requests](media/requests.effect.ts) | both |
| `ai.transcription.generate` | `@opencode/ai` `@opencode/ai/effect` | [media/transcription](media/transcription.ts) | [media/transcription](media/transcription.effect.ts) | both |
| `ai.transcription.stream` | `@opencode/ai` `@opencode/ai/effect` | [media/transcription](media/transcription.ts) | [media/transcription](media/transcription.effect.ts) | both |
| `ai.transcription.start` | `@opencode/ai` `@opencode/ai/effect` | [media/transcription-jobs](media/transcription-jobs.ts) | [media/transcription-jobs](media/transcription-jobs.effect.ts) | both |
| `ai.transcription.status` | `@opencode/ai` `@opencode/ai/effect` | [media/transcription-jobs](media/transcription-jobs.ts) | [media/transcription-jobs](media/transcription-jobs.effect.ts) | both |
| `ai.transcription.result` | `@opencode/ai` `@opencode/ai/effect` | [media/transcription-jobs](media/transcription-jobs.ts) | [media/transcription-jobs](media/transcription-jobs.effect.ts) | both |
| `ai.transcription.cancel` | `@opencode/ai` `@opencode/ai/effect` | [media/transcription-jobs](media/transcription-jobs.ts) | [media/transcription-jobs](media/transcription-jobs.effect.ts) | both |
| `AIErrorReason` | `@opencode/ai/effect` | — | — | not covered |
| `AssistantMessage` | `@opencode/ai/effect` | — | — | not covered |
| `CacheHint` | `@opencode/ai/effect` | — | — | not covered |
| `CachePolicy` | `@opencode/ai/effect` | — | — | not covered |
| `CachePolicyObject` | `@opencode/ai/effect` | — | — | not covered |
| `CacheTTL` | `@opencode/ai/effect` | — | — | not covered |
| `ChoiceAnswer` | `@opencode/ai/effect` | — | — | not covered |
| `ChoiceQuestion` | `@opencode/ai/effect` | — | — | not covered |
| `ChoiceValue` | `@opencode/ai/effect` | — | — | not covered |
| `CompactionCheckpointResponse` | `@opencode/ai/effect` | — | — | not covered |
| `CompactionResponse` | `@opencode/ai/effect` | — | — | not covered |
| `ContentBlockID` | `@opencode/ai/effect` | — | — | not covered |
| `ContentPart` | `@opencode/ai/effect` | — | — | not covered |
| `DecisionAnswer` | `@opencode/ai/effect` | — | — | not covered |
| `DecisionErrorAnswer` | `@opencode/ai/effect` | — | — | not covered |
| `DecisionErrorReason` | `@opencode/ai/effect` | — | — | not covered |
| `DecisionJsonPart` | `@opencode/ai/effect` | — | — | not covered |
| `DecisionMediaPart` | `@opencode/ai/effect` | — | — | not covered |
| `DecisionModelSchema` | `@opencode/ai/effect` | — | — | not covered |
| `DecisionPart` | `@opencode/ai/effect` | — | — | not covered |
| `DecisionQuestion` | `@opencode/ai/effect` | — | — | not covered |
| `DecisionResponse` | `@opencode/ai/effect` | — | — | not covered |
| `DecisionTextPart` | `@opencode/ai/effect` | — | — | not covered |
| `EmbeddingModelSchema` | `@opencode/ai/effect` | — | — | not covered |
| `EmbeddingResponse` | `@opencode/ai/effect` | — | — | not covered |
| `EmbeddingValue` | `@opencode/ai/effect` | — | — | not covered |
| `Finish` | `@opencode/ai/effect` | — | — | not covered |
| `FinishDetails` | `@opencode/ai/effect` | — | — | not covered |
| `FinishReason` | `@opencode/ai/effect` | — | — | not covered |
| `Freeform` | `@opencode/ai/effect` | — | — | not covered |
| `GenerationOptions` | `@opencode/ai/effect` | — | — | not covered |
| `HttpContext` | `@opencode/ai/effect` | — | — | not covered |
| `HttpRateLimitDetails` | `@opencode/ai/effect` | — | — | not covered |
| `HttpTimeout` | `@opencode/ai/effect` | — | — | not covered |
| `ImageAspectRatio` | `@opencode/ai/effect` | — | — | not covered |
| `ImageEvent` | `@opencode/ai/effect` | — | — | not covered |
| `ImageModelSchema` | `@opencode/ai/effect` | — | — | not covered |
| `ImageResponse` | `@opencode/ai/effect` | — | — | not covered |
| `JsonSchema` | `@opencode/ai/effect` | — | — | not covered |
| `LanguageModelSchema` | `@opencode/ai/effect` | — | — | not covered |
| `MediaEvent` | `@opencode/ai/effect` | — | — | not covered |
| `MessageRole` | `@opencode/ai/effect` | — | — | not covered |
| `NativeMetadata` | `@opencode/ai/effect` | — | — | not covered |
| `NativeOptions` | `@opencode/ai/effect` | — | — | not covered |
| `PartialResponse` | `@opencode/ai/effect` | — | — | not covered |
| `PredicateAnswer` | `@opencode/ai/effect` | — | — | not covered |
| `PredicateQuestion` | `@opencode/ai/effect` | — | — | not covered |
| `RawEvent` | `@opencode/ai/effect` | — | — | not covered |
| `ReasoningDelta` | `@opencode/ai/effect` | — | — | not covered |
| `ReasoningEffort` | `@opencode/ai/effect` | — | — | not covered |
| `ReasoningEnd` | `@opencode/ai/effect` | — | — | not covered |
| `ReasoningStart` | `@opencode/ai/effect` | — | — | not covered |
| `RequestEncoding` | `@opencode/ai/effect` | — | — | not covered |
| `ResponseID` | `@opencode/ai/effect` | — | — | not covered |
| `ScoreAnswer` | `@opencode/ai/effect` | — | — | not covered |
| `ScoreQuestion` | `@opencode/ai/effect` | — | — | not covered |
| `SpeechEvent` | `@opencode/ai/effect` | — | — | not covered |
| `SpeechModelSchema` | `@opencode/ai/effect` | — | — | not covered |
| `SpeechResponse` | `@opencode/ai/effect` | — | — | not covered |
| `SpeechTimestamp` | `@opencode/ai/effect` | — | — | not covered |
| `SpeechVoice` | `@opencode/ai/effect` | — | — | not covered |
| `StepFinish` | `@opencode/ai/effect` | — | — | not covered |
| `StepStart` | `@opencode/ai/effect` | — | — | not covered |
| `SystemMessage` | `@opencode/ai/effect` | — | — | not covered |
| `TextDelta` | `@opencode/ai/effect` | — | — | not covered |
| `TextEnd` | `@opencode/ai/effect` | — | — | not covered |
| `TextStart` | `@opencode/ai/effect` | — | — | not covered |
| `TimeoutScope` | `@opencode/ai/effect` | — | — | not covered |
| `ToolCall` | `@opencode/ai/effect` | — | — | not covered |
| `ToolCallID` | `@opencode/ai/effect` | — | — | not covered |
| `ToolChanges` | `@opencode/ai/effect` | — | — | not covered |
| `ToolChoice` | `@opencode/ai/effect` | — | — | not covered |
| `ToolFailure` | `@opencode/ai/effect` | — | [tools/bash-agent](tools/bash-agent.effect.ts) | Effect only |
| `ToolInputDelta` | `@opencode/ai/effect` | — | — | not covered |
| `ToolInputEnd` | `@opencode/ai/effect` | — | — | not covered |
| `ToolInputError` | `@opencode/ai/effect` | — | — | not covered |
| `ToolInputStart` | `@opencode/ai/effect` | — | — | not covered |
| `ToolMessage` | `@opencode/ai/effect` | — | — | not covered |
| `ToolResult` | `@opencode/ai/effect` | — | — | not covered |
| `ToolRuntime` | `@opencode/ai/effect` | — | — | not covered |
| `TranscriptionEvent` | `@opencode/ai/effect` | — | — | not covered |
| `TranscriptionModelSchema` | `@opencode/ai/effect` | — | — | not covered |
| `TranscriptionResponse` | `@opencode/ai/effect` | — | — | not covered |
| `TranscriptionSegment` | `@opencode/ai/effect` | — | — | not covered |
| `TranscriptionTimestamps` | `@opencode/ai/effect` | — | — | not covered |
| `TranscriptionWord` | `@opencode/ai/effect` | — | — | not covered |
| `TransportOperation` | `@opencode/ai/effect` | — | — | not covered |
| `TransportType` | `@opencode/ai/effect` | — | — | not covered |
| `Usage` | `@opencode/ai/effect` | — | — | not covered |
| `UserMessage` | `@opencode/ai/effect` | — | — | not covered |
| `VideoAspectRatio` | `@opencode/ai/effect` | — | — | not covered |
| `VideoEvent` | `@opencode/ai/effect` | — | — | not covered |
| `VideoModelSchema` | `@opencode/ai/effect` | — | — | not covered |
| `VideoResponse` | `@opencode/ai/effect` | — | — | not covered |
| `Test` | `@opencode/ai/testing` | — | [testing/test-llm](testing/test-llm.effect.ts) | Effect only |
| `TestAI` | `@opencode/ai/testing` | — | [testing/test-ai](testing/test-ai.effect.ts) | Effect only |
| `TestLLM` | `@opencode/ai/testing` | — | [testing/test-ai](testing/test-ai.effect.ts), [testing/test-llm](testing/test-llm.effect.ts) | Effect only |
| `compileRequest` | `@opencode/ai/testing` | — | [testing/test-ai](testing/test-ai.effect.ts) | Effect only |
| `complete` | `@opencode/ai/testing` | — | [testing/test-llm](testing/test-llm.effect.ts) | Effect only |
| `failAfter` | `@opencode/ai/testing` | — | [testing/test-llm](testing/test-llm.effect.ts) | Effect only |
| `hangAfter` | `@opencode/ai/testing` | — | [testing/test-llm](testing/test-llm.effect.ts) | Effect only |
| `layer` | `@opencode/ai/testing` | — | [testing/test-llm](testing/test-llm.effect.ts) | Effect only |
| `stop` | `@opencode/ai/testing` | — | [testing/test-llm](testing/test-llm.effect.ts) | Effect only |
| `text` | `@opencode/ai/testing` | — | [testing/test-ai](testing/test-ai.effect.ts), [testing/test-llm](testing/test-llm.effect.ts) | Effect only |
| `textWithUsage` | `@opencode/ai/testing` | — | [testing/test-llm](testing/test-llm.effect.ts) | Effect only |
| `toolCall` | `@opencode/ai/testing` | — | [testing/test-llm](testing/test-llm.effect.ts) | Effect only |
| `toolCalls` | `@opencode/ai/testing` | — | [testing/test-llm](testing/test-llm.effect.ts) | Effect only |
| `ChatCompletions` | `@opencode/ai/apis` | [providers/catalog](providers/catalog.ts), [providers/provider-make](providers/provider-make.ts) | [providers/catalog](providers/catalog.effect.ts), [providers/provider-make](providers/provider-make.effect.ts) | both |
| `CohereChat` | `@opencode/ai/apis` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `Converse` | `@opencode/ai/apis` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `Gemini` | `@opencode/ai/apis` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `Interactions` | `@opencode/ai/apis` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `Messages` | `@opencode/ai/apis` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `MistralChat` | `@opencode/ai/apis` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `OpenAIEmbeddings` | `@opencode/ai/apis` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `OpenAIImages` | `@opencode/ai/apis` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `Responses` | `@opencode/ai/apis` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `SystemOne` | `@opencode/ai/apis` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `Extraction` | `@opencode/ai/experimental` | — | — | not covered |
| `ExtractionResponse` | `@opencode/ai/experimental` | — | — | not covered |
| `Realtime` | `@opencode/ai/experimental` | — | — | not covered |
| `cloudflareWorkersAIExtractionModel` | `@opencode/ai/experimental` | — | — | not covered |
| `alibaba` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `amazonBedrock` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `anthropic` | `@opencode/ai/providers` | [providers/built-in](providers/built-in.ts), [tools/bash-agent](tools/bash-agent.ts) | [providers/built-in](providers/built-in.effect.ts), [tools/bash-agent](tools/bash-agent.effect.ts) | both |
| `anthropicCompatible` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `assemblyai` | `@opencode/ai/providers` | [media/requests](media/requests.ts), [media/transcription-jobs](media/transcription-jobs.ts) | [media/requests](media/requests.effect.ts), [media/transcription-jobs](media/transcription-jobs.effect.ts) | both |
| `azure` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `baseten` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `byteplus` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `cartesia` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `cerebras` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `cloudflareAIGateway` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `cloudflareWorkersAI` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `cohere` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `deepgram` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `deepinfra` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `deepseek` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `digitalocean` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `elevenlabs` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `fireworks` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `google` | `@opencode/ai/providers` | [media/google-interactions-image](media/google-interactions-image.ts), [providers/built-in](providers/built-in.ts) | [media/google-interactions-image](media/google-interactions-image.effect.ts), [providers/built-in](providers/built-in.effect.ts) | both |
| `googleVertex` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `groq` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `meta` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `minimax` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `mistral` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `moonshot` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `openai` | `@opencode/ai/providers` | [basics/conversation](basics/conversation.ts), [basics/generate](basics/generate.ts), [basics/messages](basics/messages.ts) and 29 more | [basics/conversation](basics/conversation.effect.ts), [basics/generate](basics/generate.effect.ts), [basics/messages](basics/messages.effect.ts) and 30 more | both |
| `openaiCompatible` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `opencode` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `openrouter` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `togetherai` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `typesafeAI` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `venice` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `vercelAIGateway` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `volcengine` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `xai` | `@opencode/ai/providers` | [media/requests](media/requests.ts), [media/video-jobs](media/video-jobs.ts), [media/video-stream](media/video-stream.ts) and 1 more | [media/requests](media/requests.effect.ts), [media/video-jobs](media/video-jobs.effect.ts), [media/video-stream](media/video-stream.effect.ts) and 1 more | both |
| `zai` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
| `zaiCodingPlan` | `@opencode/ai/providers` | [providers/catalog](providers/catalog.ts) | [providers/catalog](providers/catalog.effect.ts) | both |
<!-- /audit -->
<!-- prettier-ignore-end -->
