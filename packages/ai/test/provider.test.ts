import { describe, expect, test } from "bun:test"
import { Effect, Schema, Stream } from "effect"
import { Headers } from "effect/http"
import { ai, AI, type LanguageModel, Message, ToolDefinition } from "../src/effect.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { Provider } from "../src/provider.js"
import { DeepSeek } from "../src/providers/deepseek.js"
import { Auth } from "../src/route/auth.js"
import { compileRequest } from "../src/route/client.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, observe, type Call } from "./lib/http.js"
import { legacyDeepSeek } from "./lib/legacy-deepseek.js"
import { deltaChunk, usageChunk } from "./lib/openai-chunks.js"
import { sseEvents } from "./lib/sse.js"
import { weatherTool, weatherToolLoopRequest } from "./recorded-scenarios.js"

const ChatCompletions = OpenAIChat.api
const ChatV2 = { ...ChatCompletions, name: "chat-v2" as const, path: "/v2/chat/completions" }

const example = Provider.make({
  id: "example",
  baseURL: "https://api.example.test/v1",
  auth: Provider.apiKey("EXAMPLE_API_KEY"),
  capabilities: { store: false, tools: { strict: true } },
  models: { "big-*": { store: true }, "big-2*": { tools: { strict: false } } },
  apis: {
    language: [
      ChatCompletions,
      {
        api: ChatV2,
        baseURL: "https://v2.example.test",
        diagnosticID: "example-v2",
        metadataKey: "example-v2",
        capabilities: { streamUsage: false, tools: { choice: ["auto"] } },
      },
    ],
  },
}).with({ apiKey: "fixture" })

const authHeaders = (model: LanguageModel) =>
  Effect.runPromise(
    Auth.toEffect(model.route.auth)({
      request: {},
      method: "POST",
      url: "https://x.test",
      body: "",
      headers: Headers.empty,
    }),
  )

describe("Provider.model", () => {
  test("is a plain record naming the provider, the model and any pinned API", () => {
    expect(example.model("m")).toEqual({ provider: example, id: "m" })
    expect(example.model("m", { api: "chat-v2" })).toEqual({ provider: example, id: "m", api: "chat-v2" })
  })
})

describe("Provider.bind", () => {
  test("binds the kind's first API unless one is pinned", () => {
    const chat = Provider.bind(example.model("m"), "language")
    expect(chat.provider).toBe("example")
    expect(chat.route.id).toBe("example-chat-completions")
    expect(chat.route.endpoint.baseURL).toBe("https://api.example.test/v1")
    expect(chat.route.providerMetadataKey).toBeUndefined()
    const v2 = Provider.bind(example.model("m", { api: "chat-v2" }), "language")
    expect(v2.route.id).toBe("example-v2")
    expect(v2.route.endpoint.baseURL).toBe("https://v2.example.test")
    expect(v2.route.providerMetadataKey).toBe("example-v2")
  })

  test("rejects a kind or an API the provider does not serve", () => {
    expect(() => Provider.bind(example.model("m"), "image" as never)).toThrow("example serves no image API")
    expect(() => Provider.bind({ provider: example, id: "m", api: "responses" }, "language")).toThrow(
      "does not serve a language API named responses",
    )
  })

  test("layers capabilities: API, provider, entry, then model patterns in order", () => {
    expect(Provider.bind(example.model("small"), "language").capabilities).toEqual({
      store: false,
      tools: { strict: true },
    })
    expect(Provider.bind(example.model("BIG-2", { api: "chat-v2" }), "language").capabilities).toEqual({
      store: true,
      streamUsage: false,
      tools: { strict: false, choice: ["auto"] },
    })
  })

  test("needs a base URL for an HTTP API", () => {
    const bare = Provider.make({ id: "bare", auth: Provider.keyless, apis: { language: ChatCompletions } })
    expect(() => Provider.bind(bare.model("m"), "language")).toThrow("bare needs a baseURL for chat-completions")
    expect(Provider.bind(bare.with({ baseURL: "https://x.test" }).model("m"), "language").route.endpoint.baseURL).toBe(
      "https://x.test",
    )
  })

  test("rejects an API listed twice in one kind", () => {
    expect(() =>
      Provider.make({
        id: "twice",
        auth: Provider.keyless,
        // @ts-expect-error the same API name twice in one kind
        apis: { language: [ChatCompletions, { api: ChatCompletions, baseURL: "https://other.test" }] },
      }),
    ).toThrow("Provider twice lists language API chat-completions twice")
  })
})

describe("Provider.with", () => {
  test("returns a changed copy and leaves the provider as it was", () => {
    const patched = example.with({ baseURL: "https://proxy.test", headers: { a: "1" }, query: { v: "1" } }).with({
      headers: { b: "2" },
      body: { extra: true },
      providerOptions: { reasoningEffort: "high" },
    })
    const model = Provider.bind(patched.model("m", { api: "chat-v2" }), "language")
    expect(model.route.endpoint.baseURL).toBe("https://proxy.test")
    expect(model.route.endpoint.query).toEqual({ v: "1" })
    expect(model.options).toEqual({
      http: { headers: { a: "1", b: "2" }, body: { extra: true } },
      providerOptions: { reasoningEffort: "high" },
    })
    const original = Provider.bind(example.model("m"), "language")
    expect(original.route.endpoint.baseURL).toBe("https://api.example.test/v1")
    expect(original.options).toBeUndefined()
  })

  test("resolves auth by kind", async () => {
    expect((await authHeaders(Provider.bind(example.model("m"), "language"))).authorization).toBe("Bearer fixture")
    const keyFree = Provider.bind(example.with({ apiKey: false }).model("m"), "language")
    expect((await authHeaders(keyFree)).authorization).toBeUndefined()
    const custom = Provider.make({
      id: "custom",
      baseURL: "https://custom.test",
      auth: Provider.custom(Auth.headers({ "x-key": "custom" })),
      apis: { language: ChatCompletions },
    })
    expect((await authHeaders(Provider.bind(custom.model("m"), "language")))["x-key"]).toBe("custom")
  })
})

describe("Provider settings", () => {
  const regional = Provider.make({
    id: "regional",
    auth: Provider.apiKey("REGIONAL_API_KEY"),
    settings: Schema.Struct({ region: Schema.String }),
    resolve: (input) => ({
      baseURL: input.baseURL ?? `https://${input.settings.region}.regional.test/${input.modelID}`,
      headers: { "x-api": input.api },
    }),
    apis: { language: ChatCompletions },
  })

  test("resolve derives host facts from the provider's settings", () => {
    const model = Provider.bind(regional.with({ region: "eu" }).model("m"), "language")
    expect(model.route.endpoint.baseURL).toBe("https://eu.regional.test/m")
    const override = Provider.bind(
      regional.with({ region: "eu", baseURL: "https://proxy.test" }).model("m"),
      "language",
    )
    expect(override.route.endpoint.baseURL).toBe("https://proxy.test")
  })

  test("decodes the settings when a model is bound", () => {
    expect(() => Provider.bind(regional.model("m"), "language")).toThrow("Invalid regional settings")
    const unresolved = Provider.make({
      id: "unresolved",
      baseURL: "https://unresolved.test",
      auth: Provider.keyless,
      settings: Schema.Struct({ region: Schema.String }),
      apis: { language: ChatCompletions },
    })
    expect(() => Provider.bind(unresolved.with({ region: 1 as never }).model("m"), "language")).toThrow(
      "Invalid unresolved settings",
    )
  })

  it.effect("the entrypoint splits flat settings into connection, the provider's own and provider options", () =>
    Effect.gen(function* () {
      const model = Provider.entrypoint(regional, { kind: "language" })("m", {
        apiKey: "k",
        region: "us",
        headers: { "x-extra": "1" },
        body: { extra: true },
        reasoningEffort: "high",
      })
      expect(model.route.endpoint.baseURL).toBe("https://us.regional.test/m")
      expect(model.options).toEqual({
        http: { headers: { "x-extra": "1" }, body: { extra: true } },
        providerOptions: { reasoningEffort: "high" },
      })
      const compiled = yield* compileRequest(ai.request({ model, prompt: "hi" }))
      expect(compiled.body).toMatchObject({ reasoning_effort: "high" })
      expect(compiled.body).not.toHaveProperty("region")
    }),
  )
})

const scenarios: Record<string, (model: LanguageModel) => ReturnType<typeof ai.request>> = {
  text: (model) => ai.request({ model, prompt: "Reply with exactly: Hello!", maxTokens: 20, temperature: 0 }),
  "tool call": (model) => ai.request({ ...weatherToolLoopRequest({ model }), tools: [weatherTool] }),
  "cached tool history": (model) =>
    ai.request({
      model,
      system: "You are concise.",
      messages: [
        Message.user("What is the weather in Paris?"),
        Message.assistant([{ type: "tool-call", id: "call_1", name: "get_weather", input: { city: "Paris" } }]),
        Message.tool({ id: "call_1", name: "get_weather", result: { temperature: 22 } }),
      ],
      tools: [
        ToolDefinition.make({ name: "get_weather", description: "Weather", inputSchema: weatherTool.inputSchema }),
      ],
      cache: "auto",
      affinity: "session-1",
    }),
}

const settings = {
  "api key": { apiKey: "fixture" },
  "no key": { apiKey: false },
  "gateway with options": {
    apiKey: "fixture",
    baseURL: "https://gateway.test/v1",
    headers: { "x-app": "opencode" },
    body: { service_tier: "priority" },
    reasoningEffort: "high",
  },
} satisfies Record<string, DeepSeek.Settings>

const send = (request: ReturnType<typeof ai.request>) =>
  Effect.gen(function* () {
    const calls: Array<Call> = []
    yield* AI.stream(request).pipe(
      Stream.runDrain,
      Effect.provide(
        dynamicResponse((input) =>
          observe(calls, input).pipe(
            Effect.map(() =>
              input.respond(
                sseEvents(deltaChunk({ role: "assistant", content: "Hi" }), deltaChunk({}, "stop"), usageChunk({})),
                { headers: { "content-type": "text/event-stream" } },
              ),
            ),
          ),
        ),
      ),
    )
    // Trace headers differ per request.
    return calls.map((call) => ({
      ...call,
      headers: Object.fromEntries(
        [...call.headers.entries()].filter(([name]) => name !== "b3" && name !== "traceparent"),
      ),
    }))
  })

describe("DeepSeek on Provider.make", () => {
  Object.entries(settings).forEach(([label, input]) =>
    Object.entries(scenarios).forEach(([name, scenario]) =>
      it.effect(`sends what its route sent: ${label}, ${name}`, () =>
        Effect.gen(function* () {
          const model = DeepSeek.model("deepseek-chat", input)
          const legacy = legacyDeepSeek("deepseek-chat", input)
          expect(model.route.id).toBe("deepseek-chat")
          expect(model.route.providerMetadataKey).toBe("deepseek")
          expect(model.route.endpoint).toEqual(legacy.route.endpoint)
          expect(model.options).toEqual(legacy.options)
          expect(model.compatibility).toEqual(legacy.compatibility)
          expect(model.capabilities).toEqual(legacy.capabilities)
          const compiled = yield* compileRequest(scenario(model))
          const expected = yield* compileRequest(scenario(legacy))
          expect({ ...compiled, model: undefined }).toEqual({ ...expected, model: undefined })
          expect(yield* send(scenario(model))).toEqual(yield* send(scenario(legacy)))
        }),
      ),
    ),
  )
})
