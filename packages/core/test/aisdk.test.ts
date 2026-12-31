import { APICallError, UnsupportedFunctionalityError } from "@ai-sdk/provider"
import type {
  LanguageModelV2,
  LanguageModelV2StreamPart,
  LanguageModelV3,
  LanguageModelV3CallOptions,
  LanguageModelV3StreamPart,
} from "@ai-sdk/provider"
import { createOpenAICompatible } from "@ai-sdk/openai-compatible"
import { AISDK } from "@opencode/core/aisdk"
import { ModelRetry } from "@opencode/core/model-retry"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import {
  AI,
  ai,
  AIError,
  CompactionPart,
  HttpContext,
  Media,
  Message,
  ProviderID,
  type TextRequest,
} from "@opencode/ai/effect"
import { expect } from "bun:test"
import { Effect, Fiber, Layer, Stream } from "effect"
import { TestClock } from "effect/testing"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { testEffect } from "./lib/effect"

const it = testEffect(AISDK.locationLayer)

const model = (packageName: string, settings: Provider.Settings = {}): Model.RuntimeInfo => ({
  ...Model.Info.make({
    ...Model.Info.default(Provider.ID.make("test-provider"), Model.ID.make("catalog-model")),
    modelID: Model.ID.make("api-model"),
    package: Provider.aisdk(packageName),
    limit: { context: 100, output: 20 },
  }),
  settings,
})

const streamModel = (events: ReadonlyArray<LanguageModelV3StreamPart>): LanguageModelV3 => ({
  specificationVersion: "v3",
  provider: "test",
  modelId: "test",
  supportedUrls: {},
  doGenerate: () => Promise.reject(new Error("Unexpected non-streaming request")),
  doStream: () =>
    Promise.resolve({
      stream: new ReadableStream({
        start(controller) {
          events.forEach((event) => controller.enqueue(event))
          controller.close()
        },
      }),
    }),
})

const usage = {
  inputTokens: { total: 1, noCache: 1, cacheRead: 0, cacheWrite: 0 },
  outputTokens: { total: 1, text: 0, reasoning: 0 },
} as const

const client = AI.layer.pipe(
  Layer.provide(
    Layer.succeed(
      HttpClient.HttpClient,
      HttpClient.make(() => Effect.die("Unexpected HTTP request")),
    ),
  ),
)

// The client, its HTTP answering every request with one chat completion chunk after `observe` sees it.
const answering = (observe: (request: HttpClientRequest.HttpClientRequest) => Effect.Effect<unknown>) =>
  AI.layer.pipe(
    Layer.provide(
      Layer.succeed(
        HttpClient.HttpClient,
        HttpClient.make((request) =>
          observe(request).pipe(
            Effect.as(
              HttpClientResponse.fromWeb(
                request,
                new Response(chatChunk("answered"), { headers: { "content-type": "text/event-stream" } }),
              ),
            ),
          ),
        ),
      ),
    ),
  )

// Fails each call with the AI SDK call options the bridge built, so a test can read them.
class Sent {
  constructor(readonly options: LanguageModelV3CallOptions) {}
}
const recorder: LanguageModelV3 = { ...streamModel([]), doStream: (options) => Promise.reject(new Sent(options)) }

const sentOptions = (request: TextRequest) =>
  ai.stream(request, { retry: false }).pipe(
    Stream.runDrain,
    Effect.flip,
    Effect.provide(client),
    Effect.flatMap((error) =>
      "cause" in error.reason && error.reason.cause instanceof Sent
        ? Effect.succeed(error.reason.cause.options)
        : Effect.die(error),
    ),
  )

it.effect("rejects native provider compaction rather than silently dropping replay state", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = { languageModel: () => streamModel([]) }
    })
    const resolved = yield* aisdk.model(model("@ai-sdk/openai"))
    const error = yield* ai
      .stream(
        ai.request({
          model: resolved,
          messages: [
            Message.assistant(
              CompactionPart.make({
                provider: ProviderID.make("test-provider"),
                encrypted: "opaque",
              }),
            ),
          ],
        }),
      )
      .pipe(Stream.runDrain, Effect.flip, Effect.provide(client))
    expect(error.reason._tag).toBe("Unsupported")
    expect(error.message).toContain("cannot replay")
    if (error.reason._tag === "Unsupported") expect(error.reason.operation).toBe("compaction-replay")
  }),
)

it.effect("keys language models by package and flattened overlays", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    const loaded: string[] = []
    yield* aisdk.hook.sdk((event) => {
      loaded.push(event.package)
      event.sdk = { languageModel: () => ({ package: event.package }) }
    })

    const first = yield* aisdk.language(model("first", { region: "us-east-1" }))
    const second = yield* aisdk.language(model("second", { region: "us-east-1" }))
    const third = yield* aisdk.language(model("second", { region: "us-west-2" }))

    expect(first).not.toBe(second)
    expect(second).not.toBe(third)
    expect(loaded).toEqual(["first", "second", "second"])
  }),
)

it.effect("uses canonical names and metadata without merging connection cache partitions", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    const loaded: string[] = []
    yield* aisdk.hook.sdk((event) => {
      loaded.push(`${event.model.providerID}:${event.options.name}`)
      event.sdk = createOpenAICompatible({
        ...event.options,
        name: String(event.options.name),
        baseURL: String(event.options.baseURL),
      })
    })
    const input = {
      ...model("@ai-sdk/openai-compatible", { baseURL: "https://proxy.example/v1", reasoningEffort: "high" }),
      providerID: Provider.ID.make("work"),
      canonical: Provider.ID.openai,
    }
    const first = yield* aisdk.language(input)
    const second = yield* aisdk.language({ ...input, providerID: Provider.ID.make("personal") })
    const plain = yield* aisdk.language({ ...input, canonical: undefined })

    expect(yield* aisdk.language(input)).toBe(first)
    expect(first).not.toBe(second)
    expect(first).not.toBe(plain)
    expect(first).toMatchObject({ modelId: "api-model", provider: "openai.chat" })
    expect(plain.provider).toBe("work.chat")
    expect(loaded).toEqual(["work:openai", "personal:openai", "work:work"])

    const resolved = yield* aisdk.model(input)
    expect(resolved).toMatchObject({ id: "api-model", provider: "openai" })
    expect(resolved.api.metadataKey).toBe("openai")
    const bodies: unknown[] = []
    yield* ai.generate(ai.request({ model: resolved, prompt: "Hello" })).pipe(
      Effect.provide(
        answering((request) =>
          HttpClientRequest.toWeb(request).pipe(
            Effect.flatMap((web) => Effect.promise(() => web.json())),
            Effect.map((body) => bodies.push(body)),
            Effect.orDie,
          ),
        ),
      ),
    )
    expect(bodies).toMatchObject([{ reasoning_effort: "high" }])
  }),
)

it.effect("projects request settings, headers, and body overlays", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    let body: unknown
    let options: Record<string, unknown> | undefined
    yield* aisdk.hook.sdk((event) => {
      body = event.options.body
      options = event.options
      event.sdk = { languageModel: () => recorder }
    })

    const input = model("@ai-sdk/google", {
      apiKey: "secret",
      thinkingConfig: { thinkingBudget: 1024 },
      compaction: { type: "native" },
      cache: { ttl: "1h" },
      encoding: "gzip",
      timeout: 600_000,
      transport: "websocket",
    })
    const resolved = yield* aisdk.model({
      ...input,
      headers: { "x-test": "header" },
      body: { safety_setting: "strict" },
    })
    const prepared = yield* sentOptions(
      ai.request({
        model: resolved,
        prompt: "Hello",
        native: { safetySettings: [{ category: "HARM_CATEGORY_HARASSMENT", threshold: "BLOCK_NONE" }] },
      }),
    )

    expect(prepared.providerOptions).toEqual({
      google: {
        thinkingConfig: { thinkingBudget: 1024 },
        safetySettings: [{ category: "HARM_CATEGORY_HARASSMENT", threshold: "BLOCK_NONE" }],
      },
    })
    expect(prepared.headers).toEqual({ "x-test": "header" })
    expect(body).toEqual({ safety_setting: "strict" })
    for (const key of ["compaction", "cache", "encoding", "timeout", "transport"])
      expect(options).not.toHaveProperty(key)
  }),
)

it.effect("lowers chronological system updates to wrapped user messages", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = { languageModel: () => recorder }
    })

    const resolved = yield* aisdk.model(model("opaque-provider"))
    const prepared = yield* sentOptions(
      ai.request({
        model: resolved,
        system: "Initial instructions.",
        messages: [
          Message.user("Before."),
          Message.system("Updated <rules> & constraints."),
          Message.assistant("After."),
        ],
      }),
    )

    expect(prepared.prompt).toEqual([
      { role: "system", content: "Initial instructions." },
      { role: "user", content: [{ type: "text", text: "Before." }] },
      {
        role: "user",
        content: [
          {
            type: "text",
            text: "<system-update>\nUpdated &lt;rules&gt; &amp; constraints.\n</system-update>",
          },
        ],
      },
      { role: "assistant", content: [{ type: "text", text: "After." }] },
    ])
  }),
)

it.effect("leaves max output tokens unset when the request omits them", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = { languageModel: () => recorder }
    })

    const resolved = yield* aisdk.model({
      ...model("@openrouter/ai-sdk-provider"),
      limit: { context: 500_000, output: 500_000 },
    })
    const prepared = yield* sentOptions(ai.request({ model: resolved, prompt: "Hello" }))

    expect(prepared.maxOutputTokens).toBeUndefined()
  }),
)

it.effect("maps pro reasoning bodies to AI SDK provider options", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    let body: unknown
    yield* aisdk.hook.sdk((event) => {
      body = event.options.body
      event.sdk = { languageModel: () => recorder }
    })

    const resolved = yield* aisdk.model({
      ...model("@ai-sdk/openai"),
      body: { reasoning: { mode: "pro" } },
    })
    const prepared = yield* sentOptions(ai.request({ model: resolved, prompt: "Hello" }))

    expect(body).toBeUndefined()
    expect(prepared.providerOptions).toEqual({
      openai: { forceReasoning: true, reasoningMode: "pro" },
    })
  }),
)

it.effect("maps package-specific AI SDK provider option keys", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = { languageModel: () => recorder }
    })

    const effort = { reasoningEffort: "high" }
    const sapEffort = { modelParams: { reasoning_effort: "high" } }
    const cases = [
      ["@ai-sdk/amazon-bedrock/mantle", "openai", effort, { ...effort, forceReasoning: true }],
      ["@ai-sdk/openai-compatible", "test-provider", effort],
      ["@jerome-benoit/sap-ai-provider-v2", "sap-ai", sapEffort],
      ["@jerome-benoit/sap-ai-provider", "sap-ai", sapEffort],
      ["ai-gateway-provider", "openaiCompatible", effort],
    ] as const
    for (const [packageName, key, settings, expected = settings] of cases) {
      const resolved = yield* aisdk.model(model(packageName, settings))
      const prepared = yield* sentOptions(ai.request({ model: resolved, prompt: "Hello" }))
      expect(prepared.providerOptions).toEqual({ [key]: expected })
    }
  }),
)

it.effect("forces reasoning and projects both Azure AI SDK namespaces", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = { languageModel: () => recorder }
    })

    const openai = yield* aisdk.model(model("@ai-sdk/openai", { reasoningEffort: "high" }))
    const openaiPrepared = yield* sentOptions(ai.request({ model: openai, prompt: "Hello" }))
    expect(openaiPrepared.providerOptions).toEqual({
      openai: { reasoningEffort: "high", forceReasoning: true },
    })

    const azure = yield* aisdk.model(model("@ai-sdk/azure", { reasoningEffort: "high" }))
    const azurePrepared = yield* sentOptions(ai.request({ model: azure, prompt: "Hello" }))
    expect(azurePrepared.providerOptions).toEqual({
      openai: { reasoningEffort: "high", forceReasoning: true },
      azure: { reasoningEffort: "high", forceReasoning: true },
    })
  }),
)

it.effect("routes AI Gateway model options by upstream prefix", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = { languageModel: () => recorder }
    })

    const anthropic = yield* aisdk.model({
      ...model("@ai-sdk/gateway", {
        gateway: { order: ["anthropic"] },
        thinking: { type: "adaptive" },
      }),
      modelID: Model.ID.make("anthropic/claude-sonnet-5"),
    })
    const anthropicPrepared = yield* sentOptions(ai.request({ model: anthropic, prompt: "Hello" }))
    expect(anthropicPrepared.providerOptions).toEqual({
      gateway: { order: ["anthropic"] },
      anthropic: { thinking: { type: "adaptive" } },
    })

    const bedrock = yield* aisdk.model({
      ...model("@ai-sdk/gateway", { reasoningConfig: { type: "enabled" } }),
      modelID: Model.ID.make("amazon/nova-2-lite"),
    })
    const bedrockPrepared = yield* sentOptions(ai.request({ model: bedrock, prompt: "Hello" }))
    expect(bedrockPrepared.providerOptions).toEqual({
      bedrock: { reasoningConfig: { type: "enabled" } },
    })

    const openai = yield* aisdk.model({
      ...model("@ai-sdk/gateway", { gateway: { order: ["openai"] } }),
      modelID: Model.ID.make("openai/gpt-5.5"),
    })
    const openaiPrepared = yield* sentOptions(
      ai.request({ model: openai, prompt: "Hello", native: { textVerbosity: "low" } }),
    )
    expect(openaiPrepared.providerOptions).toEqual({
      gateway: { order: ["openai"] },
      openai: { textVerbosity: "low" },
    })

    const fallback = yield* aisdk.model({
      ...model("@ai-sdk/gateway", { reasoningEffort: "high" }),
      modelID: Model.ID.make("deepseek/deepseek-v4"),
    })
    const fallbackPrepared = yield* sentOptions(ai.request({ model: fallback, prompt: "Hello" }))
    expect(fallbackPrepared.providerOptions).toEqual({
      deepseek: { reasoningEffort: "high" },
    })
  }),
)

it.effect("closes the open AI SDK reasoning part when the next one starts", () =>
  Effect.gen(function* () {
    // AI SDK OpenAI Responses can start summary part 1 before part 0 ends, then end both at item completion (#50662).
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = {
        languageModel: () =>
          streamModel([
            { type: "reasoning-start", id: "rs_1:0", providerMetadata: { gateway: { generationId: "gen_1" } } },
            { type: "reasoning-start", id: "rs_1:1" },
            { type: "reasoning-delta", id: "rs_1:1", delta: "Second summary" },
            { type: "reasoning-end", id: "rs_1:0", providerMetadata: { gateway: { encrypted: "late" } } },
            { type: "reasoning-end", id: "rs_1:1", providerMetadata: { gateway: { encrypted: "final" } } },
            { type: "finish", finishReason: { unified: "stop", raw: "stop" }, usage },
          ]),
      }
    })

    const resolved = yield* aisdk.model(model("@ai-sdk/gateway"))
    const events = Array.from(
      yield* ai
        .stream(ai.request({ model: resolved, prompt: "Think" }))
        .pipe(Stream.runCollect, Effect.provide(client)),
    )

    expect(events.filter((event) => event.type.startsWith("reasoning-"))).toEqual([
      { type: "reasoning-start", id: "rs_1:0", native: { gateway: { generationId: "gen_1" } } },
      { type: "reasoning-end", id: "rs_1:0" },
      { type: "reasoning-start", id: "rs_1:1", native: undefined },
      { type: "reasoning-delta", id: "rs_1:1", text: "Second summary", native: undefined },
      { type: "reasoning-end", id: "rs_1:1", native: { gateway: { encrypted: "final" } } },
    ])
  }),
)

it.effect("normalizes repeated, reopened, and overlapping AI SDK fragment boundaries", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = {
        languageModel: () =>
          streamModel([
            // Older xAI Responses repeat the start for every summary part.
            { type: "reasoning-start", id: "rs_1" },
            { type: "reasoning-start", id: "rs_1" },
            { type: "reasoning-delta", id: "rs_1", delta: "First" },
            { type: "reasoning-end", id: "rs_1" },
            // xAI Chat keeps streaming an ended reasoning id after an empty tool_calls chunk.
            { type: "reasoning-delta", id: "rs_1", delta: "Second" },
            { type: "reasoning-end", id: "rs_1" },
            // xAI Responses ends every message item only when the stream flushes.
            { type: "text-start", id: "msg_1" },
            { type: "text-delta", id: "msg_1", delta: "One" },
            { type: "text-start", id: "msg_2" },
            { type: "text-delta", id: "msg_2", delta: "Two" },
            { type: "text-end", id: "msg_1" },
            { type: "text-end", id: "msg_2" },
            { type: "finish", finishReason: { unified: "stop", raw: "stop" }, usage },
          ]),
      }
    })

    const resolved = yield* aisdk.model(model("@ai-sdk/gateway"))
    const events = Array.from(
      yield* ai
        .stream(ai.request({ model: resolved, prompt: "Think" }))
        .pipe(Stream.runCollect, Effect.provide(client)),
    )

    expect(
      events.filter((event) => event.type.startsWith("reasoning-") || event.type.startsWith("text-")),
    ).toMatchObject([
      { type: "reasoning-start", id: "rs_1" },
      { type: "reasoning-delta", id: "rs_1", text: "First" },
      { type: "reasoning-end", id: "rs_1" },
      { type: "reasoning-start", id: "rs_1" },
      { type: "reasoning-delta", id: "rs_1", text: "Second" },
      { type: "reasoning-end", id: "rs_1" },
      { type: "text-start", id: "msg_1" },
      { type: "text-delta", id: "msg_1", text: "One" },
      { type: "text-end", id: "msg_1" },
      { type: "text-start", id: "msg_2" },
      { type: "text-delta", id: "msg_2", text: "Two" },
      { type: "text-end", id: "msg_2" },
    ])
  }),
)

it.effect("projects replay metadata onto AI SDK prompt parts", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = { languageModel: () => recorder }
    })

    const resolved = yield* aisdk.model(model("@ai-sdk/anthropic"))
    expect(resolved.api.metadataKey).toBe("anthropic")
    const prepared = yield* sentOptions(
      ai.request({
        model: resolved,
        messages: [
          Message.assistant([
            { type: "text", text: "Answer", native: { anthropic: { cacheControl: { type: "ephemeral" } } } },
            { type: "text", text: " without metadata" },
            { type: "reasoning", text: "Think", native: { anthropic: { signature: "signed" } } },
            {
              type: "tool-call",
              id: "hosted",
              name: "web_search",
              input: { query: "Effect" },
              providerExecuted: true,
              native: { anthropic: { blockType: "server_tool_use" } },
            },
          ]),
        ],
      }),
    )

    expect(prepared.prompt).toEqual([
      {
        role: "assistant",
        content: [
          {
            type: "text",
            text: "Answer",
            providerOptions: { anthropic: { cacheControl: { type: "ephemeral" } } },
          },
          {
            type: "text",
            text: " without metadata",
            providerOptions: undefined,
          },
          {
            type: "reasoning",
            text: "Think",
            providerOptions: { anthropic: { signature: "signed" } },
          },
          {
            type: "tool-call",
            toolCallId: "hosted",
            toolName: "web_search",
            input: { query: "Effect" },
            providerExecuted: true,
            providerOptions: { anthropic: { blockType: "server_tool_use" } },
          },
        ],
      },
    ])
  }),
)

it.effect("normalizes file data across AI SDK prompt parts", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = { languageModel: () => recorder }
    })

    const resolved = yield* aisdk.model(model("opaque-provider"))
    const bytes = new Uint8Array([0, 1, 2, 3])
    const prepared = yield* sentOptions(
      ai.request({
        model: resolved,
        messages: [
          Message.user([
            { type: "media", media: Media.bytes(bytes, "image/png"), filename: "bytes.png" },
            { type: "media", media: Media.base64("AAAA", "image/png"), filename: "base64.png" },
            {
              type: "media",
              media: Media.fromDataUrl("data:image/png;charset=utf-8;base64,AQID"),
              filename: "inline.png",
            },
            { type: "media", media: Media.url("https://example.com/image.png", { mediaType: "image/png" }) },
            { type: "media", media: Media.base64("s3://bucket/image.png", "image/png") },
          ]),
          Message.assistant({
            type: "media",
            media: Media.url("http://example.com/document.pdf", { mediaType: "application/pdf" }),
            filename: "document.pdf",
          }),
          Message.tool({
            id: "call_1",
            name: "screenshot",
            result: {
              type: "content",
              value: [{ type: "file", uri: "data:image/png;base64,BAUG", mime: "image/png", name: "tool.png" }],
            },
          }),
        ],
      }),
    )

    expect(prepared.prompt).toEqual([
      {
        role: "user",
        content: [
          { type: "file", mediaType: "image/png", data: bytes, filename: "bytes.png" },
          { type: "file", mediaType: "image/png", data: "AAAA", filename: "base64.png" },
          { type: "file", mediaType: "image/png", data: "AQID", filename: "inline.png" },
          {
            type: "file",
            mediaType: "image/png",
            data: new URL("https://example.com/image.png"),
            filename: undefined,
          },
          { type: "file", mediaType: "image/png", data: "s3://bucket/image.png", filename: undefined },
        ],
      },
      {
        role: "assistant",
        content: [
          {
            type: "file",
            mediaType: "application/pdf",
            data: new URL("http://example.com/document.pdf"),
            filename: "document.pdf",
          },
        ],
      },
      {
        role: "tool",
        content: [
          {
            type: "tool-result",
            toolCallId: "call_1",
            toolName: "screenshot",
            output: { type: "text", value: "Media attached in the following user message." },
            providerOptions: undefined,
          },
        ],
      },
      {
        role: "user",
        content: [
          { type: "text", text: "Attached media from tool result:" },
          { type: "file", mediaType: "image/png", data: "BAUG", filename: "tool.png" },
        ],
      },
    ])
  }),
)

const chatChunk = (text: string) =>
  `data: ${JSON.stringify({
    id: "response-1",
    object: "chat.completion.chunk",
    created: 0,
    model: "api-model",
    choices: [{ index: 0, delta: { content: text }, finish_reason: "stop" }],
  })}\n\ndata: [DONE]\n\n`

// A request on a provider with its own `fetch`, which it carries as sessions send it.
const compatibleRequest = Effect.fn(function* (customFetch: typeof fetch, settings: Provider.Settings = {}) {
  const aisdk = yield* AISDK.Service
  yield* aisdk.hook.sdk((event) => {
    event.sdk = createOpenAICompatible({
      ...event.options,
      name: String(event.options.name),
      baseURL: String(event.options.baseURL),
    })
  })
  const configured = { apiKey: "test", baseURL: "https://example.test/v1", fetch: customFetch, ...settings }
  return ai.request({
    model: yield* aisdk.model(model("@ai-sdk/openai-compatible", configured)),
    prompt: "Hello",
    http: { fetch: AISDK.requestFetch(configured) },
  })
})

it.effect("sends AI SDK requests through the client's HTTP when the provider names no fetch", () =>
  Effect.gen(function* () {
    const sent: string[] = []
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = createOpenAICompatible({
        ...event.options,
        name: String(event.options.name),
        baseURL: String(event.options.baseURL),
      })
    })
    const resolved = yield* aisdk.model(
      model("@ai-sdk/openai-compatible", { apiKey: "test", baseURL: "https://example.test/v1" }),
    )
    const response = yield* ai
      .generate(ai.request({ model: resolved, prompt: "Hello" }))
      .pipe(Effect.provide(answering((request) => Effect.sync(() => sent.push(request.url)))))

    expect(sent).toEqual(["https://example.test/v1/chat/completions"])
    expect(Message.text(response.message)).toBe("answered")
  }),
)

it.effect("replaces only the audio and video an AI SDK package refuses to encode", () =>
  Effect.gen(function* () {
    const messages: unknown[] = []
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = createOpenAICompatible({
        ...event.options,
        name: "test",
        baseURL: "https://example.test/v1",
        transformRequestBody: (body) => {
          messages.push(body.messages)
          return body
        },
      })
    })
    const media = (type: string, filename: string) =>
      ({ type: "media", media: Media.base64("AAAA", type), filename }) as const
    yield* ai
      .stream({
        model: yield* aisdk.model(model("test-audio-provider")),
        messages: [
          Message.user([
            media("audio/wav", "clip.wav"),
            media("audio/flac", "clip.flac"),
            media("audio/ogg", "clip.ogg"),
            media("video/mp4", "clip.mp4"),
          ]),
        ],
      })
      .pipe(Stream.runDrain, Effect.provide(answering(() => Effect.void)))

    expect(messages).toEqual([
      [
        {
          role: "user",
          content: [
            { type: "input_audio", input_audio: { data: "AAAA", format: "wav" } },
            {
              type: "text",
              text: 'ERROR: Cannot read "clip.flac" (the ai-sdk API does not support audio/flac input). Inform the user.',
            },
            {
              type: "text",
              text: 'ERROR: Cannot read "clip.ogg" (the ai-sdk API does not support audio/ogg input). Inform the user.',
            },
            {
              type: "text",
              text: 'ERROR: Cannot read "clip.mp4" (the ai-sdk API does not support video/mp4 input). Inform the user.',
            },
          ],
        },
      ],
    ])
  }),
)

it.effect("keeps audio when an AI SDK package refuses video without naming its type", () =>
  Effect.gen(function* () {
    const prompts: LanguageModelV3CallOptions["prompt"][] = []
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = {
        languageModel: () => ({
          ...streamModel([]),
          doStream: (options: LanguageModelV3CallOptions) => {
            prompts.push(options.prompt)
            return prompts.length === 1
              ? Promise.reject(new UnsupportedFunctionalityError({ functionality: "video understanding" }))
              : streamModel([{ type: "finish", finishReason: { unified: "stop", raw: "stop" }, usage }]).doStream(
                  options,
                )
          },
        }),
      }
    })
    yield* ai
      .stream({
        model: yield* aisdk.model(model("test-video-provider")),
        messages: [
          Message.user([
            { type: "media", media: Media.base64("AAAA", "audio/wav"), filename: "clip.wav" },
            { type: "media", media: Media.base64("AAAA", "video/mp4") },
          ]),
        ],
      })
      .pipe(Stream.runDrain, Effect.provide(client))

    expect(prompts[1]).toEqual([
      {
        role: "user",
        content: [
          { type: "file", mediaType: "audio/wav", data: "AAAA", filename: "clip.wav" },
          {
            type: "text",
            text: "ERROR: Cannot read video (the ai-sdk API does not support video/mp4 input). Inform the user.",
          },
        ],
      },
    ])
  }),
)

it.effect("routes AI SDK requests and responses through HTTP hook middleware", () =>
  Effect.gen(function* () {
    const sent: Array<{ url: string; headers: Headers; body: string }> = []
    const request = yield* compatibleRequest(
      Object.assign(
        async (input: Parameters<typeof fetch>[0], init?: RequestInit) => {
          sent.push({
            url: String(input),
            headers: new Headers(init?.headers),
            body: String(init?.body),
          })
          return new Response(chatChunk("upstream"), { headers: { "content-type": "text/event-stream" } })
        },
        { preconnect: fetch.preconnect },
      ),
    )
    const seen: string[] = []
    const events = yield* ai
      .stream(request, {
        http: (request, handler) =>
          Effect.gen(function* () {
            // Read the body twice the way session hooks do, to prove it is not a single-use stream.
            const first = yield* HttpClientRequest.toWeb(request)
            const second = yield* HttpClientRequest.toWeb(request)
            seen.push(`${request.method} ${request.url}`)
            seen.push(yield* Effect.promise(() => first.text()))
            seen.push(yield* Effect.promise(() => second.text()))
            const upstream = yield* handler(HttpClientRequest.setHeader(request, "x-hook", "applied"))
            seen.push(`status ${upstream.status}`)
            return HttpClientResponse.fromWeb(
              upstream.request,
              new Response(chatChunk("rewritten"), { headers: { "content-type": "text/event-stream" } }),
            )
          }),
      })
      .pipe(Stream.runCollect, Effect.provide(client))

    expect(sent).toHaveLength(1)
    expect(sent[0]?.url).toBe("https://example.test/v1/chat/completions")
    expect(sent[0]?.headers.get("x-hook")).toBe("applied")
    expect(sent[0]?.headers.get("authorization")).toBe("Bearer test")
    expect(JSON.parse(sent[0]?.body ?? "")).toMatchObject({ model: "api-model" })
    expect(seen).toEqual(["POST https://example.test/v1/chat/completions", sent[0]?.body, sent[0]?.body, "status 200"])
    expect(
      Array.from(events)
        .filter((event) => event.type === "text-delta")
        .map((event) => event.text),
    ).toEqual(["rewritten"])
  }),
)

it.effect("sends AI SDK requests directly when no HTTP hook middleware is attached", () =>
  Effect.gen(function* () {
    const bodies: unknown[] = []
    const request = yield* compatibleRequest(
      Object.assign(
        async (_input: Parameters<typeof fetch>[0], init?: RequestInit) => {
          bodies.push(init?.body)
          return new Response(chatChunk("upstream"), { headers: { "content-type": "text/event-stream" } })
        },
        { preconnect: fetch.preconnect },
      ),
    )
    const events = yield* ai.stream(request).pipe(Stream.runCollect, Effect.provide(client))
    expect(bodies).toHaveLength(1)
    expect(typeof bodies[0]).toBe("string")
    expect(
      Array.from(events)
        .filter((event) => event.type === "text-delta")
        .map((event) => event.text),
    ).toEqual(["upstream"])
  }),
)

it.effect("sends each request through the provider's own fetch, unless a client certificate is set", () =>
  Effect.gen(function* () {
    const inits: Array<BunFetchRequestInit | undefined> = []
    const custom = Object.assign(
      async (_input: Parameters<typeof fetch>[0], init?: BunFetchRequestInit) => {
        inits.push(init)
        return new Response("ok")
      },
      { preconnect: fetch.preconnect },
    )
    const sender = AISDK.requestFetch({ fetch: custom })
    if (sender === undefined) return yield* Effect.die("expected the provider's fetch")
    yield* Effect.promise(() => sender("https://example.test", { method: "POST" }))
    expect(inits).toMatchObject([{ method: "POST", timeout: false }])
    expect(AISDK.requestFetch({ fetch: custom, tls: { cert: "cert", key: "key" } })).toBeUndefined()
    expect(AISDK.requestFetch({})).toBeUndefined()
  }),
)

it.effect("fails with a retryable transport error when response headers time out", () =>
  Effect.gen(function* () {
    const sending = Promise.withResolvers<void>()
    const customFetch = Object.assign(
      (_input: Parameters<typeof fetch>[0], init?: RequestInit) =>
        new Promise<Response>((_, reject) => {
          sending.resolve()
          init?.signal?.addEventListener("abort", () => reject(init.signal?.reason), { once: true })
        }),
      { preconnect: fetch.preconnect },
    )
    const request = yield* compatibleRequest(customFetch, { headerTimeout: 25 })
    const failed = yield* ai
      .generate(request, { retry: false })
      .pipe(Effect.provide(client), Effect.flip, Effect.forkChild)
    yield* Effect.promise(() => sending.promise)
    yield* TestClock.adjust("25 millis")
    const error = yield* Fiber.join(failed)

    expect(error.reason).toMatchObject({ _tag: "Timeout", operation: "request", scope: "headers" })
    expect(error.isRetryable).toBeTrue()
  }),
)

it.effect("emits malformed AI SDK tool input without executing it", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    const raw = '{"query":"partial'
    yield* aisdk.hook.sdk((event) => {
      event.sdk = {
        languageModel: () =>
          streamModel([
            { type: "tool-input-start", id: "call_1", toolName: "lookup" },
            { type: "tool-input-delta", id: "call_1", delta: raw },
            { type: "tool-input-end", id: "call_1" },
            { type: "tool-call", toolCallId: "call_1", toolName: "lookup", input: raw },
            { type: "finish", finishReason: { unified: "tool-calls", raw: "tool_calls" }, usage },
          ]),
      }
    })

    const resolved = yield* aisdk.model(model("test-ai-sdk"))
    const events = Array.from(
      yield* ai
        .stream(ai.request({ model: resolved, prompt: "Lookup" }))
        .pipe(Stream.runCollect, Effect.provide(client)),
    )

    expect(events.find((event) => event.type === "tool-input-error")).toMatchObject({
      id: "call_1",
      name: "lookup",
      raw,
    })
    expect(events.some((event) => event.type === "tool-input-end")).toBeTrue()
    expect(events.some((event) => event.type === "tool-call")).toBeFalse()
    expect(events.find((event) => event.type === "finish")).toMatchObject({ reason: "tool-calls", raw: "tool_calls" })
  }),
)

it.effect("keeps malformed provider-executed AI SDK input terminal", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    const raw = '{"query":"partial'
    yield* aisdk.hook.sdk((event) => {
      event.sdk = {
        languageModel: () =>
          streamModel([
            { type: "tool-input-start", id: "call_1", toolName: "web_search", providerExecuted: true },
            { type: "tool-input-delta", id: "call_1", delta: raw },
            { type: "tool-input-end", id: "call_1" },
            {
              type: "tool-call",
              toolCallId: "call_1",
              toolName: "web_search",
              input: raw,
              providerExecuted: true,
            },
          ]),
      }
    })

    const resolved = yield* aisdk.model(model("hosted-test-ai-sdk"))
    const error = yield* ai
      .generate(ai.request({ model: resolved, prompt: "Search" }))
      .pipe(Effect.provide(client), Effect.flip)

    expect(error).toBeInstanceOf(AIError)
    expect(error.message).toContain("Invalid JSON input for aisdk tool call web_search")
  }),
)

it.effect("keeps provider-executed AI SDK string results as text", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = {
        languageModel: () =>
          streamModel([
            { type: "tool-call", toolCallId: "text", toolName: "web_search", input: "{}", providerExecuted: true },
            { type: "tool-result", toolCallId: "text", toolName: "web_search", result: "a\nb" },
            { type: "tool-call", toolCallId: "json", toolName: "web_search", input: "{}", providerExecuted: true },
            { type: "tool-result", toolCallId: "json", toolName: "web_search", result: { hits: 1 } },
            { type: "finish", finishReason: { unified: "stop", raw: "stop" }, usage },
          ]),
      }
    })

    const resolved = yield* aisdk.model(model("hosted-test-ai-sdk"))
    const events = yield* ai
      .stream(ai.request({ model: resolved, prompt: "Search" }))
      .pipe(Stream.runCollect, Effect.provide(client))

    expect(
      Array.from(events)
        .filter((event) => event.type === "tool-result")
        .map((event) => event.result),
    ).toEqual([
      { type: "text", value: "a\nb" },
      { type: "json", value: { hits: 1 } },
    ])
  }),
)

const failingModel = (failure: unknown): LanguageModelV3 => ({
  specificationVersion: "v3",
  provider: "test",
  modelId: "test",
  supportedUrls: {},
  doGenerate: () => Promise.reject(new Error("Unexpected non-streaming request")),
  doStream: () => Promise.reject(failure),
})

const streamFailure = (failure: unknown, streamed = false) =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = {
        languageModel: () => (streamed ? streamModel([{ type: "error", error: failure }]) : failingModel(failure)),
      }
    })
    const resolved = yield* aisdk.model(model("test-ai-sdk"))
    return yield* ai
      .generate(ai.request({ model: resolved, prompt: "Hello" }), { retry: false })
      .pipe(Effect.provide(client), Effect.flip)
  })

it.effect("preserves non-empty AI SDK error messages", () =>
  Effect.gen(function* () {
    const cause = new Error("Bad Request")
    const error = yield* streamFailure(cause)
    expect(error).toBeInstanceOf(AIError)
    expect(error.message).toBe("Bad Request")
    expect(error.reason).toBeInstanceOf(AIError.Provider)
    expect(error.reason).toBeInstanceOf(Error)
    expect(error.cause).toBe(error.reason)
    expect(error.reason.cause).toBe(cause)
  }),
)

Object.values({
  object: { error: { message: "Provider busy", metadata: { requestId: "stream-request", retryable: true } } },
  string: '{"error":"Provider busy","requestId":"stream-request"}',
}).forEach((payload) => {
  it.effect(`preserves ${typeof payload} AI SDK stream error payloads in the runtime body`, () =>
    Effect.gen(function* () {
      const error = yield* streamFailure(payload, true)
      const body = typeof payload === "string" ? payload : JSON.stringify(payload)
      expect(error.reason.body).toBe(body)
      expect(error.reason.cause).toBe(payload)
    }),
  )
})

// Shapes the Vercel AI Gateway streams when the upstream rejects a request.
Object.entries({
  "type validation": {
    name: "AI_TypeValidationError",
    value: { error: { type: "invalid_request_error", message: "Bad max_tokens" } },
  },
  invalid_request: { code: "invalid_request", message: "Bad max_tokens" },
}).forEach(([shape, failure]) =>
  it.effect(`reads gateway ${shape} stream errors as invalid requests`, () =>
    Effect.gen(function* () {
      const error = yield* streamFailure(failure, true)
      expect(error.message).toBe("Bad max_tokens")
      expect(error.reason).toBeInstanceOf(AIError.InvalidRequest)
    }),
  ),
)

it.effect("does not copy Error request internals into the provider body", () =>
  Effect.gen(function* () {
    const cause = Object.assign(new Error("Connection failed"), {
      requestBodyValues: { prompt: "private prompt" },
      requestHeaders: { authorization: "Bearer private-token" },
    })
    cause.cause = cause
    const error = yield* streamFailure(cause, true)
    expect(error.reason.body).toBeUndefined()
    expect(error.reason.cause).toBe(cause)
    expect(error.message).toBe("Connection failed")
  }),
)

it.effect("preserves existing AI errors and their retry semantics unchanged", () =>
  Effect.gen(function* () {
    const failure = new AIError({
      reason: new AIError.RateLimit({
        message: "Provider is busy",
        retryAfterMs: 7000,
        body: '{"error":"busy"}',
        http: new HttpContext({ url: "https://api.example.com/chat", status: 429, headers: { "retry-after": "7" } }),
        cause: new Error("original provider failure"),
      }),
    })
    const error = yield* streamFailure(failure)
    expect(error).toBe(failure)
    expect(error.reason).toBe(failure.reason)
    expect(error.reason).toBeInstanceOf(AIError.RateLimit)
    expect(error.cause).toBe(error.reason)
    expect(error.isRetryable).toBeTrue()
  }),
)

it.effect("classifies a failed response the AI SDK got like a built-in API's", () =>
  Effect.gen(function* () {
    const body = JSON.stringify({ error: { message: "Slow down" } })
    const request = yield* compatibleRequest(
      Object.assign(async () => new Response(body, { status: 429, headers: { "retry-after": "7" } }), {
        preconnect: fetch.preconnect,
      }),
    )
    const error = yield* ai.generate(request, { retry: false }).pipe(Effect.provide(client), Effect.flip)
    expect(error.reason).toMatchObject({ _tag: "RateLimit", message: "Slow down", retryAfterMs: 7000, body })
    expect(error.reason.http?.status).toBe(429)
  }),
)

it.effect("keeps the code of a host name that didn't resolve", () =>
  Effect.gen(function* () {
    const request = yield* compatibleRequest(
      Object.assign(
        async () => {
          throw Object.assign(new Error("getaddrinfo ENOTFOUND api.example.com"), { code: "ENOTFOUND" })
        },
        { preconnect: fetch.preconnect },
      ),
    )
    const error = yield* ai.generate(request, { retry: false }).pipe(Effect.provide(client), Effect.flip)
    expect(error.reason).toMatchObject({ _tag: "Network", operation: "request", code: "ENOTFOUND" })
    expect(ModelRetry.isUnreachable(error)).toBeTrue()
  }),
)

it.effect("keeps unrecognized error codes on the unknown provider path", () =>
  Effect.gen(function* () {
    const error = yield* streamFailure(Object.assign(new Error("kaput"), { code: "E_SOMETHING_ELSE" }), true)
    expect(error.reason).toBeInstanceOf(AIError.Provider)
  }),
)

it.effect("fails a successful response the AI SDK couldn't process by the SDK's message", () =>
  Effect.gen(function* () {
    const cause = new APICallError({
      message: "Failed to process successful response",
      url: "https://api.example.com/chat",
      requestBodyValues: {},
      statusCode: 200,
      responseHeaders: { "Content-Type": "application/json" },
      responseBody: "",
    })
    const error = yield* streamFailure(cause)
    expect(error.reason).toMatchObject({
      _tag: "Provider",
      problem: "unknown",
      message: "Failed to process successful response",
      http: { url: "https://api.example.com/chat", status: 200, headers: { "content-type": "application/json" } },
    })
    expect(error.reason.cause).toBe(cause)
  }),
)

it.effect("classifies a failed response an SDK reports without our fetch like one our fetch saw", () =>
  Effect.gen(function* () {
    const error = yield* streamFailure(
      new APICallError({
        message: "Too Many Requests",
        url: "https://api.example.com/chat",
        requestBodyValues: {},
        statusCode: 429,
        responseHeaders: { "retry-after": "7" },
      }),
    )
    expect(error.reason).toMatchObject({ _tag: "RateLimit", retryAfterMs: 7000 })
    expect(error.reason.http?.status).toBe(429)
  }),
)

const streamModelV2 = (events: ReadonlyArray<LanguageModelV2StreamPart>): LanguageModelV2 => ({
  specificationVersion: "v2",
  provider: "test-v2",
  modelId: "test-v2",
  supportedUrls: {},
  doGenerate: () => Promise.reject(new Error("Unexpected non-streaming request")),
  doStream: () =>
    Promise.resolve({
      stream: new ReadableStream({
        start(controller) {
          events.forEach((event) => controller.enqueue(event))
          controller.close()
        },
      }),
    }),
})

it.effect("normalizes LanguageModelV2 string finish reasons and flat usage", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    const cases = [
      {
        pkg: "v2-stop",
        finishReason: "stop" as const,
        expected: "stop" as const,
        v2Usage: { inputTokens: 100, outputTokens: 40, totalTokens: 140, cachedInputTokens: 30, reasoningTokens: 10 },
        expectedUsage: {
          inputTokens: 100,
          nonCachedInputTokens: 70,
          cacheReadInputTokens: 30,
          outputTokens: 40,
          reasoningTokens: 10,
          totalTokens: 140,
        },
      },
      {
        pkg: "v2-tool-calls",
        finishReason: "tool-calls" as const,
        expected: "tool-calls" as const,
        v2Usage: { inputTokens: 5, outputTokens: 1, totalTokens: 6 },
        expectedUsage: {
          inputTokens: 5,
          nonCachedInputTokens: 5,
          outputTokens: 1,
          totalTokens: 6,
        },
      },
      {
        pkg: "v2-other",
        finishReason: "other" as const,
        expected: "unknown" as const,
        v2Usage: { inputTokens: undefined, outputTokens: undefined, totalTokens: undefined },
        expectedUsage: undefined,
      },
      {
        pkg: "v2-unknown",
        finishReason: "unknown" as const,
        expected: "unknown" as const,
        v2Usage: { inputTokens: 20, outputTokens: 10, totalTokens: undefined, cachedInputTokens: 50 },
        expectedUsage: {
          inputTokens: 20,
          nonCachedInputTokens: 0,
          cacheReadInputTokens: 50,
          outputTokens: 10,
          totalTokens: 30,
        },
      },
    ]

    for (const entry of cases) {
      yield* aisdk.hook.sdk((event) => {
        if (event.package !== entry.pkg) return
        event.sdk = {
          languageModel: () =>
            streamModelV2([
              { type: "text-start", id: "t1" },
              { type: "text-delta", id: "t1", delta: "PONG" },
              { type: "text-end", id: "t1" },
              { type: "finish", finishReason: entry.finishReason, usage: entry.v2Usage },
            ]),
        }
      })

      const resolved = yield* aisdk.model(model(entry.pkg))
      const events = Array.from(
        yield* ai
          .stream(ai.request({ model: resolved, prompt: "Ping" }))
          .pipe(Stream.runCollect, Effect.provide(client)),
      )
      const finish = events.find((event) => event.type === "finish")
      expect(finish).toMatchObject({ reason: entry.expected, raw: undefined })
      if (entry.expectedUsage === undefined) expect(finish?.usage).toBeUndefined()
      if (entry.expectedUsage !== undefined) expect(finish?.usage).toMatchObject(entry.expectedUsage)
    }
  }),
)

it.effect("maps LanguageModelV3 other finish reason to unknown while preserving raw", () =>
  Effect.gen(function* () {
    const aisdk = yield* AISDK.Service
    yield* aisdk.hook.sdk((event) => {
      event.sdk = {
        languageModel: () =>
          streamModel([{ type: "finish", finishReason: { unified: "other", raw: "provider_custom" }, usage }]),
      }
    })
    const resolved = yield* aisdk.model(model("v3-other"))
    const events = Array.from(
      yield* ai.stream(ai.request({ model: resolved, prompt: "Ping" })).pipe(Stream.runCollect, Effect.provide(client)),
    )
    expect(events.find((event) => event.type === "finish")).toMatchObject({
      reason: "unknown",
      raw: "provider_custom",
    })
  }),
)
