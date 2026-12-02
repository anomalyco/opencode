import { describe, expect } from "bun:test"
import { Effect, Stream } from "effect"
import { HttpClientRequest } from "effect/http"
import { Api } from "../src/api.js"
import { ai, AI, type LanguageModel, Message, StreamEvent, ToolDefinition } from "../src/effect.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { AuthOptions } from "../src/route/auth-options.js"
import { compileRequest } from "../src/route/client.js"
import { it } from "./lib/effect.js"
import { legacyDeepSeek } from "./lib/legacy-deepseek.js"
import { dynamicResponse, observe, type Call } from "./lib/http.js"
import { deltaChunk, usageChunk } from "./lib/openai-chunks.js"
import { weatherTool, weatherToolLoopRequest } from "./recorded-scenarios.js"
import { sseEvents } from "./lib/sse.js"

const ChatCompletions = OpenAIChat.api

const deepseekHost = {
  provider: "deepseek",
  diagnosticID: "deepseek-chat",
  metadataKey: "deepseek",
  baseURL: "https://api.deepseek.com/v1",
  auth: AuthOptions.bearer({ apiKey: "fixture" }, "DEEPSEEK_API_KEY"),
} satisfies Api.Host

const bound = Api.bind(ChatCompletions, deepseekHost).model({
  id: "deepseek-chat",
  compatibility: { maxTokensField: "max_tokens" },
})
const legacy = legacyDeepSeek("deepseek-chat", { apiKey: "fixture" })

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
      providerOptions: { reasoningEffort: "high" },
      http: { headers: { "x-extra": "1" }, body: { extra: true } },
    }),
}

const response = sseEvents(
  deltaChunk({ role: "assistant", content: "Hello!" }),
  deltaChunk({}, "stop"),
  usageChunk({ prompt_tokens: 5, completion_tokens: 2, total_tokens: 7 }),
)

const send = (request: ReturnType<typeof ai.request>) =>
  Effect.gen(function* () {
    const calls: Array<Call> = []
    const events = yield* AI.stream(request).pipe(
      Stream.runCollect,
      Effect.provide(
        dynamicResponse((input) =>
          observe(calls, input).pipe(
            Effect.map(() => input.respond(response, { headers: { "content-type": "text/event-stream" } })),
          ),
        ),
      ),
    )
    return {
      events: Array.from(events),
      // Trace headers differ per request.
      calls: calls.map((call) => ({
        ...call,
        headers: Object.fromEntries(
          [...call.headers.entries()].filter(([name]) => name !== "b3" && name !== "traceparent"),
        ),
      })),
    }
  })

describe("Api.bind", () => {
  Object.entries(scenarios).forEach(([name, scenario]) => {
    it.effect(`compiles ChatCompletions on the DeepSeek host like DeepSeek's route: ${name}`, () =>
      Effect.gen(function* () {
        const compiled = yield* compileRequest(scenario(bound))
        const expected = yield* compileRequest(scenario(legacy))
        expect(compiled.route).toBe("deepseek-chat")
        expect({ ...compiled, model: undefined }).toEqual({ ...expected, model: undefined })
        expect(compiled.model.route.providerMetadataKey).toBe(expected.model.route.providerMetadataKey)
        expect(compiled.model.route.endpoint).toEqual(expected.model.route.endpoint)
        const sent = yield* send(scenario(bound))
        const legacySent = yield* send(scenario(legacy))
        expect(sent.calls).toHaveLength(1)
        expect(sent).toEqual(legacySent)
      }),
    )
  })

  it.effect("merges the API's capabilities under the host's and the caller's", () =>
    Effect.gen(function* () {
      const api = { ...ChatCompletions, capabilities: { store: false, tools: { strict: true } } }
      const model = Api.bind(api, { ...deepseekHost, capabilities: { tools: { choice: ["auto"] } } }).model({
        id: "m",
        capabilities: { store: true },
      })
      expect(model.capabilities).toEqual({ store: true, tools: { strict: true, choice: ["auto"] } })
      // The layer lives on the route, so a configured copy and a model's own route keep it.
      expect(model.route.with({ id: "other" }).model({ id: "m" }).capabilities).toEqual({
        store: false,
        tools: { strict: true, choice: ["auto"] },
      })
      expect(Api.bind(ChatCompletions, deepseekHost).model({ id: "m" }).capabilities).toBeUndefined()
    }),
  )

  it.effect("sends the host's query and headers over the API's", () =>
    Effect.gen(function* () {
      const api = { ...ChatCompletions, headers: () => ({ "x-version": "1", "x-pin": "api" }) }
      const model = Api.bind(api, { ...deepseekHost, query: { v: "2" }, headers: { "x-pin": "host" } }).model({
        id: "m",
      })
      const sent = yield* send(ai.request({ model, prompt: "hi" }))
      expect(sent.calls[0]?.url).toBe("https://api.deepseek.com/v1/chat/completions?v=2")
      expect(sent.calls[0]?.headers).toMatchObject({ "x-version": "1", "x-pin": "host" })
    }),
  )
})

describe("Api variants", () => {
  it.effect("a spread keeps the parent's codec and changes only what it names", () =>
    Effect.gen(function* () {
      const Variant = { ...ChatCompletions, name: "chat-v2" as const, path: "/v2/chat" }
      expect(Variant.protocol).toBe(ChatCompletions.protocol)
      expect(Variant.transport).toBe(ChatCompletions.transport)
      const model = Api.bind(Variant, { ...deepseekHost, diagnosticID: "deepseek-v2" }).model({
        id: "deepseek-chat",
        compatibility: { maxTokensField: "max_tokens" },
      })
      const compiled = yield* compileRequest(scenarios.text(model))
      expect(compiled.route).toBe("deepseek-v2")
      expect(compiled.body).toEqual((yield* compileRequest(scenarios.text(legacy))).body)
      expect((yield* send(scenarios.text(model))).calls[0]?.url).toBe("https://api.deepseek.com/v1/v2/chat")
    }),
  )

  it.effect("framing builds the same HTTP transport", () =>
    Effect.gen(function* () {
      const framed = Api.http({
        name: "chat-completions",
        kind: "language",
        protocol: OpenAIChat.protocol,
        path: OpenAIChat.PATH,
        framing: OpenAIChat.framing,
      })
      const model = Api.bind(framed, deepseekHost).model({
        id: "deepseek-chat",
        compatibility: { maxTokensField: "max_tokens" },
      })
      expect(yield* send(scenarios["tool call"](model))).toEqual(yield* send(scenarios["tool call"](legacy)))
    }),
  )
})

describe("Api.make", () => {
  const echo = Api.make({
    name: "echo",
    kind: "language",
    stream: (request, model) =>
      Stream.make(
        StreamEvent.textDelta({
          id: "text-0",
          text: `${model.id}:${request.messages.length}`,
        }),
        StreamEvent.finish({ reason: "stop" }),
      ),
  })
  const model = Api.bind(echo, { provider: "local", diagnosticID: "local-echo" }).model({ id: "echo-1" })

  it.effect("streams the function's events", () =>
    Effect.gen(function* () {
      const events = yield* AI.stream(ai.request({ model, prompt: "hi", includeRaw: true })).pipe(
        Stream.runCollect,
        Effect.provide(dynamicResponse(() => Effect.die("custom APIs send no HTTP"))),
      )
      expect(Array.from(events)).toEqual([
        StreamEvent.textDelta({ id: "text-0", text: "echo-1:1" }),
        StreamEvent.finish({ reason: "stop" }),
      ])
    }),
  )

  it.effect("sends the function's HTTP through the executor with the caller's middleware", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const fetching = Api.bind(
        Api.make({
          name: "fetching",
          kind: "language",
          stream: (_request, _model, options) =>
            Stream.unwrap(
              options.execute(HttpClientRequest.get("https://custom.test/v1/answer")).pipe(
                Effect.flatMap((response) => response.text),
                Effect.orDie,
                Effect.map((text) =>
                  Stream.make(StreamEvent.textDelta({ id: "text-0", text }), StreamEvent.finish({ reason: "stop" })),
                ),
              ),
            ),
        }),
        { provider: "local", diagnosticID: "local-fetching" },
      ).model({ id: "m" })
      const events = yield* AI.stream(ai.request({ model: fetching, prompt: "hi" }), {
        http: (request, handler) => handler(HttpClientRequest.setHeader(request, "x-middleware", "applied")),
      }).pipe(
        Stream.runCollect,
        Effect.provide(
          dynamicResponse((input) =>
            observe(calls, input).pipe(
              Effect.map(({ call }) => input.respond(call.headers.get("x-middleware") ?? "missing")),
            ),
          ),
        ),
      )
      expect(calls.map((call) => call.url)).toEqual(["https://custom.test/v1/answer"])
      expect(Array.from(events)[0]).toMatchObject({ text: "applied" })
    }),
  )

  it.effect("compiles with the host's diagnostic id, metadata key and the whole request as body", () =>
    Effect.gen(function* () {
      const compiled = yield* compileRequest(ai.request({ model, prompt: "hi" }))
      expect(compiled.route).toBe("local-echo")
      expect(compiled.protocol).toBe("echo")
      expect(compiled.model.route.providerMetadataKey).toBeUndefined()
      expect(compiled.body).toMatchObject({ messages: [{ role: "user" }] })
    }),
  )

  it.effect("fails when the function's stream ends without finishing", () =>
    Effect.gen(function* () {
      const unfinished = Api.bind(
        Api.make({
          name: "unfinished",
          kind: "language",
          stream: () => Stream.make(StreamEvent.textDelta({ id: "t", text: "x" })),
        }),
        { provider: "local", diagnosticID: "local-unfinished" },
      ).model({ id: "m" })
      const error = yield* AI.stream(ai.request({ model: unfinished, prompt: "hi" })).pipe(
        Stream.runCollect,
        Effect.flip,
        Effect.provide(dynamicResponse(() => Effect.die("custom APIs send no HTTP"))),
      )
      expect(error.reason).toMatchObject({ classification: "incomplete-stream" })
    }),
  )
})

describe("Api.modelCapabilities", () => {
  it.effect("matches * globs case-insensitively and merges every match in order", () =>
    Effect.sync(() => {
      const models = { "big-*": { store: true, tools: { strict: true } }, "big-2*": { store: false } }
      expect(Api.modelCapabilities(models, "BIG-1")).toEqual({ store: true, tools: { strict: true } })
      expect(Api.modelCapabilities(models, "big-2")).toEqual({ store: false, tools: { strict: true } })
      expect(Api.modelCapabilities({ "a.b-*": { store: true } }, "axb-1")).toBeUndefined()
      expect(Api.modelCapabilities(undefined, "m")).toBeUndefined()
    }),
  )
})
