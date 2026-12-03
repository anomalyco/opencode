import { describe, expect } from "bun:test"
import { Effect, Stream } from "effect"
import { Api } from "../src/api.js"
import { ai, AI, type LanguageModel, Message, ToolDefinition } from "../src/effect.js"
import { AlibabaResponses } from "../src/protocols/alibaba-responses.js"
import { MetaResponses } from "../src/protocols/meta-responses.js"
import { OpenAICompatibleResponses } from "../src/protocols/openai-compatible-responses.js"
import { OpenAIResponses } from "../src/protocols/openai-responses.js"
import { OpenResponses } from "../src/protocols/open-responses.js"
import { XAIResponses } from "../src/protocols/xai-responses.js"
import * as Alibaba from "../src/providers/alibaba.js"
import * as Meta from "../src/providers/meta.js"
import * as Venice from "../src/providers/venice.js"
import * as XAI from "../src/providers/xai.js"
import type { AnyRoute } from "../src/route/client.js"
import { compileRequest } from "../src/route/client.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, observe, type Call } from "./lib/http.js"
import { sseEvents } from "./lib/sse.js"
import { weatherTool, weatherToolLoopRequest } from "./recorded-scenarios.js"

const stateless = { providerOptions: { store: false, include: ["reasoning.encrypted_content"] } }

// Each API on the host its existing route is built for. `send` is false for WebSocket channel transports, which the
// bound route shares by reference.
const cases: ReadonlyArray<{
  readonly name: string
  readonly api: Api.Any
  readonly host: Api.Host
  readonly route: AnyRoute
  readonly send: boolean
}> = [
  {
    name: "OpenResponses on Venice",
    api: OpenResponses.api,
    host: {
      provider: "venice",
      diagnosticID: "venice-responses",
      metadataKey: "venice",
      baseURL: "https://api.venice.ai/api/v1",
      options: stateless,
    },
    route: Venice.routes[1],
    send: true,
  },
  {
    name: "OpenAIResponses",
    api: OpenAIResponses.api,
    host: {
      provider: "openai",
      diagnosticID: "openai-responses",
      metadataKey: "openai",
      baseURL: OpenAIResponses.DEFAULT_BASE_URL,
      options: stateless,
    },
    route: OpenAIResponses.route,
    send: false,
  },
  {
    name: "OpenAICompatibleResponses",
    api: OpenAICompatibleResponses.api,
    host: {
      provider: "local",
      diagnosticID: "openai-compatible-responses",
      // `with({ provider })` moves the metadata namespace to the provider, as the package entrypoint does.
      metadataKey: "local",
      baseURL: "https://responses.example.test/v1",
      options: stateless,
    },
    route: OpenAICompatibleResponses.route.with({
      provider: "local",
      endpoint: { baseURL: "https://responses.example.test/v1" },
    }),
    send: true,
  },
  {
    name: "XAIResponses",
    api: XAIResponses.api,
    host: {
      provider: "xai",
      diagnosticID: "xai-responses",
      metadataKey: "xai",
      baseURL: "https://api.x.ai/v1",
      options: stateless,
    },
    route: XAI.routes[0],
    send: false,
  },
  {
    name: "AlibabaResponses",
    api: AlibabaResponses.api,
    host: {
      provider: "alibaba",
      diagnosticID: "alibaba-responses",
      metadataKey: "alibaba",
      baseURL: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
    },
    route: Alibaba.routes[2].with({ endpoint: { baseURL: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1" } }),
    send: true,
  },
  {
    name: "MetaResponses",
    api: MetaResponses.api,
    host: {
      provider: "meta",
      diagnosticID: "meta-responses",
      metadataKey: "meta",
      baseURL: "https://api.llama.com/v1",
      options: stateless,
    },
    route: Meta.routes[0].with({ endpoint: { baseURL: "https://api.llama.com/v1" } }),
    send: true,
  },
]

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
      http: { headers: { "x-extra": "1" }, body: { extra: true } },
    }),
}

const response = sseEvents(
  { type: "response.output_text.delta", item_id: "msg_1", delta: "Hello!" },
  { type: "response.completed", response: { id: "resp_1", usage: { input_tokens: 5, output_tokens: 2 } } },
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

describe("Responses APIs", () => {
  cases.forEach((input) => {
    const bound = Api.bind(input.api, input.host)

    it.effect(`${input.name} binds to the same route`, () =>
      Effect.sync(() => {
        expect(bound.id).toBe(input.route.id)
        expect(bound.provider).toBe(input.route.provider)
        expect(bound.providerMetadataKey).toBe(input.route.providerMetadataKey)
        expect(bound.protocol).toBe(input.route.protocol)
        expect(bound.endpoint).toEqual(input.route.endpoint)
        expect(bound.options).toEqual(input.route.options)
        expect(bound.compact).toEqual(input.route.compact)
        if (!input.send) expect(bound.transport).toBe(input.route.transport)
      }),
    )

    Object.entries(scenarios).forEach(([name, scenario]) => {
      it.effect(`${input.name} compiles like its route: ${name}`, () =>
        Effect.gen(function* () {
          const compiled = yield* compileRequest(scenario(bound.model({ id: "test-model" })))
          const expected = yield* compileRequest(scenario(input.route.model({ id: "test-model" })))
          expect({ ...compiled, model: undefined }).toEqual({ ...expected, model: undefined })
          if (!input.send) return
          const sent = yield* send(scenario(bound.model({ id: "test-model" })))
          expect(sent.calls).toHaveLength(1)
          expect(sent).toEqual(yield* send(scenario(input.route.model({ id: "test-model" }))))
        }),
      )
    })
  })

  it.effect("OpenAI and xAI carry their compaction operations through bind", () =>
    Effect.sync(() => {
      expect(Api.bind(OpenAIResponses.api, { provider: "openai", diagnosticID: "openai-responses" }).compact).toBe(
        OpenAIResponses.route.compact,
      )
      expect(Api.bind(XAIResponses.api, { provider: "xai", diagnosticID: "xai-responses" }).compact?.endpoint).toBe(
        XAIResponses.compact,
      )
    }),
  )
})
