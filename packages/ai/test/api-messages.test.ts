import { describe, expect } from "bun:test"
import { Effect, Stream } from "effect"
import { Api } from "../src/api.js"
import { ai, AI, type LanguageModel, Message, ToolDefinition } from "../src/effect.js"
import { AlibabaMessages } from "../src/protocols/alibaba-messages.js"
import { AnthropicMessages } from "../src/protocols/anthropic-messages.js"
import { BedrockConverse } from "../src/protocols/bedrock-converse.js"
import { Gemini } from "../src/protocols/gemini.js"
import { GoogleInteractions } from "../src/protocols/google-interactions.js"
import { MetaMessages } from "../src/protocols/meta-messages.js"
import { ZAIMessages } from "../src/protocols/zai-messages.js"
import * as Alibaba from "../src/providers/alibaba.js"
import * as AmazonBedrock from "../src/providers/amazon-bedrock.js"
import * as Anthropic from "../src/providers/anthropic.js"
import * as AnthropicCompatible from "../src/providers/anthropic-compatible.js"
import * as Google from "../src/providers/google.js"
import * as Meta from "../src/providers/meta.js"
import * as ZAICodingPlan from "../src/providers/zai-coding-plan.js"
import { compileRequest } from "../src/route/client.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, observe, type Call } from "./lib/http.js"
import { weatherTool, weatherToolLoopRequest } from "./recorded-scenarios.js"

// Each API bound on the host facts of today's route must send what that route sends.
const cases: ReadonlyArray<readonly [string, Api.Any, LanguageModel]> = [
  ["AnthropicMessages on Anthropic", AnthropicMessages.api, Anthropic.model("claude-sonnet-4-5", { apiKey: "fixture" })],
  [
    "AnthropicMessages on an Anthropic-compatible host",
    AnthropicMessages.api,
    AnthropicCompatible.model("claude-sonnet-4-5", { apiKey: "fixture", baseURL: "https://anthropic.example/v1" }),
  ],
  ["ZAIMessages on Z.AI Coding Plan", ZAIMessages.api, ZAICodingPlan.configure({ apiKey: "fixture" }).messages("glm-4.6")],
  [
    "AlibabaMessages on Alibaba",
    AlibabaMessages.api,
    Alibaba.messages("qwen3.8-max", { apiKey: "fixture", region: "eu-central-1", workspaceID: "llm-fixture" }),
  ],
  ["MetaMessages on Meta", MetaMessages.api, Meta.messagesModel("llama-5", { apiKey: "fixture" })],
  ["Gemini on Google", Gemini.api, Google.model("gemini-2.5-flash", { apiKey: "fixture" })],
  [
    "GoogleInteractions on Google",
    GoogleInteractions.api,
    Google.configure({ apiKey: "fixture" }).interactions("gemini-2.5-flash"),
  ],
  [
    "BedrockConverse on Amazon Bedrock",
    BedrockConverse.api,
    AmazonBedrock.model("anthropic.claude-sonnet-4-5", { apiKey: "fixture", region: "us-east-1" }),
  ],
]

const rebind = (api: Api.Any, legacy: LanguageModel) =>
  // oxlint-disable-next-line typescript-eslint/no-explicit-any -- the case list erases each API's body type
  Api.bind(api as Api.Http<string, any, any>, {
    provider: legacy.provider,
    diagnosticID: legacy.route.id,
    metadataKey: legacy.route.providerMetadataKey,
    baseURL: legacy.route.endpoint.baseURL,
    query: legacy.route.endpoint.query,
    auth: legacy.route.auth,
    options: legacy.route.options,
  }).model({
    id: legacy.id,
    options: legacy.options,
    capabilities: legacy.capabilities,
    compatibility: legacy.compatibility,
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
      http: { headers: { "x-extra": "1" }, body: { extra: true } },
    }),
}

// Only the outgoing request matters here, so the stream's outcome on an empty response is ignored.
const send = (request: ReturnType<typeof ai.request>) =>
  Effect.gen(function* () {
    const calls: Array<Call> = []
    yield* AI.stream(request).pipe(
      Stream.runDrain,
      Effect.exit,
      Effect.provide(dynamicResponse((input) => observe(calls, input).pipe(Effect.map(() => input.respond(""))))),
    )
    // Trace headers differ per request.
    return calls.map((call) => ({
      ...call,
      headers: Object.fromEntries(
        [...call.headers.entries()].filter(([name]) => name !== "b3" && name !== "traceparent"),
      ),
    }))
  })

describe("message and Google API values", () => {
  cases.forEach(([name, api, legacy]) => {
    const bound = rebind(api, legacy)
    Object.entries(scenarios).forEach(([scenarioName, scenario]) => {
      it.effect(`${name} sends what the route sends: ${scenarioName}`, () =>
        Effect.gen(function* () {
          const compiled = yield* compileRequest(scenario(bound))
          const expected = yield* compileRequest(scenario(legacy))
          expect({ ...compiled, model: undefined }).toEqual({ ...expected, model: undefined })
          expect(compiled.model.route.providerMetadataKey).toBe(expected.model.route.providerMetadataKey)
          expect(compiled.model.route.endpoint).toEqual(expected.model.route.endpoint)
          const sent = yield* send(scenario(bound))
          expect(sent).toHaveLength(1)
          expect(sent).toEqual(yield* send(scenario(legacy)))
        }),
      )
    })
  })
})
