import { describe, expect } from "bun:test"
import { Effect, Stream } from "effect"
import { Api } from "../src/api.js"
import { ai, AI, type LanguageModel, Message, ToolDefinition } from "../src/effect.js"
import { AlibabaChat } from "../src/protocols/alibaba-chat.js"
import { CohereChat } from "../src/protocols/cohere-chat.js"
import { MistralChat } from "../src/protocols/mistral-chat.js"
import { OpenAICompatibleChat } from "../src/protocols/openai-compatible-chat.js"
import { VeniceChat } from "../src/protocols/venice-chat.js"
import { ZAIChat } from "../src/protocols/zai-chat.js"
import { Alibaba } from "../src/providers/alibaba.js"
import { Cohere } from "../src/providers/cohere.js"
import { Mistral } from "../src/providers/mistral.js"
import { OpenAICompatible } from "../src/providers/openai-compatible.js"
import { Venice } from "../src/providers/venice.js"
import { ZAICodingPlan } from "../src/providers/zai-coding-plan.js"
import { ZAI } from "../src/providers/zai.js"
import { AuthOptions } from "../src/route/auth-options.js"
import { compileRequest } from "../src/route/client.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, observe, type Call } from "./lib/http.js"
import { weatherTool, weatherToolLoopRequest } from "./recorded-scenarios.js"

const apiKey = { apiKey: "fixture" }

// Each case binds a protocol's API on the host facts its provider uses today and expects the provider's model back.
const cases: ReadonlyArray<{ readonly name: string; readonly bound: LanguageModel; readonly legacy: LanguageModel }> =
  [
    {
      name: "OpenAICompatibleChat",
      bound: Api.bind(OpenAICompatibleChat.api, {
        provider: "acme",
        diagnosticID: "openai-compatible-chat",
        // Renaming the provider moves the route's metadata namespace off "openai" with it.
        metadataKey: "acme",
        baseURL: "https://acme.example/v1",
        auth: AuthOptions.bearer(apiKey, []),
      }).model({ id: "acme-1" }),
      legacy: OpenAICompatible.model("acme-1", { ...apiKey, baseURL: "https://acme.example/v1", provider: "acme" }),
    },
    {
      name: "ZAIChat",
      bound: Api.bind(ZAIChat.api, {
        provider: "zai",
        diagnosticID: "zai-chat",
        metadataKey: "zai",
        baseURL: "https://api.z.ai/api/paas/v4",
        auth: AuthOptions.bearer(apiKey, "ZAI_API_KEY"),
      }).model({ id: "glm-4.6", compatibility: ZAIChat.compatibility }),
      legacy: ZAI.model("glm-4.6", apiKey),
    },
    {
      name: "ZAIChat on the coding plan",
      bound: Api.bind(ZAIChat.api, {
        provider: "zai-coding-plan",
        diagnosticID: "zai-coding-chat",
        metadataKey: "zai",
        baseURL: "https://api.z.ai/api/coding/paas/v4",
        auth: AuthOptions.bearer(apiKey, "ZAI_API_KEY"),
      }).model({ id: "glm-4.6", compatibility: ZAIChat.compatibility }),
      legacy: ZAICodingPlan.model("glm-4.6", apiKey),
    },
    {
      name: "AlibabaChat",
      bound: Api.bind(AlibabaChat.api, {
        provider: "alibaba",
        diagnosticID: "alibaba-chat",
        metadataKey: "alibaba",
        baseURL: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        auth: AuthOptions.bearer(apiKey, ["DASHSCOPE_API_KEY", "ALIBABA_API_KEY"]),
      }).model({ id: "qwen-plus", compatibility: AlibabaChat.compatibility }),
      legacy: Alibaba.model("qwen-plus", { ...apiKey, region: "ap-southeast-1" }),
    },
    {
      name: "VeniceChat",
      bound: Api.bind(VeniceChat.api, {
        provider: "venice",
        diagnosticID: "venice-chat",
        metadataKey: "venice",
        baseURL: "https://api.venice.ai/api/v1",
        auth: AuthOptions.bearer(apiKey, "VENICE_API_KEY"),
      }).model({ id: "venice-uncensored", compatibility: VeniceChat.compatibility }),
      legacy: Venice.model("venice-uncensored", apiKey),
    },
    {
      name: "CohereChat",
      bound: Api.bind(CohereChat.api, {
        provider: "cohere",
        diagnosticID: "cohere-chat",
        metadataKey: "cohere",
        baseURL: CohereChat.DEFAULT_BASE_URL,
        auth: AuthOptions.bearer(apiKey, "COHERE_API_KEY"),
      }).model({ id: "command-a-03-2025" }),
      legacy: Cohere.model("command-a-03-2025", apiKey),
    },
    {
      name: "MistralChat",
      bound: Api.bind(MistralChat.api, {
        provider: "mistral",
        diagnosticID: "mistral-chat",
        metadataKey: "mistral",
        baseURL: MistralChat.DEFAULT_BASE_URL,
        auth: AuthOptions.bearer(apiKey, "MISTRAL_API_KEY"),
      }).model({ id: "mistral-large-latest" }),
      legacy: Mistral.model("mistral-large-latest", apiKey),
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

// Only the outgoing request matters here; the empty response fails the stream the same way for both models.
const sent = (request: ReturnType<typeof ai.request>) =>
  Effect.gen(function* () {
    const calls: Array<Call> = []
    yield* AI.stream(request).pipe(
      Stream.runCollect,
      Effect.exit,
      Effect.provide(
        dynamicResponse((input) =>
          observe(calls, input).pipe(
            Effect.map(() => input.respond("", { headers: { "content-type": "text/event-stream" } })),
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

describe("Chat Completions family APIs", () => {
  cases.forEach((entry) => {
    Object.entries(scenarios).forEach(([name, scenario]) => {
      it.effect(`${entry.name} binds to its provider's route: ${name}`, () =>
        Effect.gen(function* () {
          const compiled = yield* compileRequest(scenario(entry.bound))
          const expected = yield* compileRequest(scenario(entry.legacy))
          expect({ ...compiled, model: undefined }).toEqual({ ...expected, model: undefined })
          expect(compiled.model.route.providerMetadataKey).toBe(expected.model.route.providerMetadataKey)
          expect(compiled.model.route.endpoint).toEqual(expected.model.route.endpoint)
          expect(compiled.model.capabilities).toEqual(expected.model.capabilities)
          expect(compiled.model.compatibility).toEqual(expected.model.compatibility)
          const calls = yield* sent(scenario(entry.bound))
          expect(calls).toHaveLength(1)
          expect(calls).toEqual(yield* sent(scenario(entry.legacy)))
        }),
      )
    })
  })
})
