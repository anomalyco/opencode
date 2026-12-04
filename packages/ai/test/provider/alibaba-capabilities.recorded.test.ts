import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, StreamEvent, Media, Message, ToolDefinition } from "../../src/effect.js"
import { Alibaba } from "../../src/providers/alibaba.js"
import { compileRequest } from "../../src/route/client.js"
import { recordedTests } from "../recorded-test.js"
import { generateResponse } from "../lib/response.js"

const alibaba = Alibaba.alibaba({ region: "ap-southeast-1", apiKey: process.env.ALIBABA_API_KEY ?? "fixture" })
const apiName = { chat: "chat-completions", messages: "messages", responses: "responses" } as const
const record = (api: "chat" | "messages" | "responses") =>
  recordedTests({
    prefix: `alibaba-${api}`,
    provider: "alibaba",
    protocol: `alibaba-${api}`,
    requires: ["ALIBABA_API_KEY"],
    tags: ["region:ap-southeast-1"],
  })

for (const api of ["chat", "messages", "responses"] as const) {
  const recorded = record(api)
  describe(`Alibaba ${api} capabilities`, () => {
    for (const enabled of [false, true]) {
      recorded.effect.with(
        `Qwen 3.7 Plus streams thinking ${enabled ? "enabled" : "disabled"}`,
        { tags: ["thinking", "usage"] },
        () =>
          Effect.gen(function* () {
            const request = ai.request({
              model: alibaba.model("qwen3.7-plus", { api: apiName[api] }),
              providerOptions:
                api === "messages"
                  ? { thinking: { type: enabled ? "enabled" : "disabled", ...(enabled ? { budgetTokens: 1024 } : {}) } }
                  : api === "chat"
                    ? { enableThinking: enabled, ...(enabled ? { thinkingBudget: 1024 } : {}) }
                    : { enableThinking: enabled },
              prompt: "What is 173 multiplied by 219? Reply with only the final integer.",
              maxTokens: 4096,
            })
            const compiled = yield* compileRequest(request)
            expect(api === "messages" ? compiled.body.thinking.type : compiled.body.enable_thinking).toBe(
              api === "messages" ? (enabled ? "enabled" : "disabled") : enabled,
            )
            const response = yield* generateResponse(request)
            expect(response.text.replaceAll(",", "")).toContain("37887")
            expect(response.reasoning.length > 0).toBe(enabled)
            expect(response.finish.reason).toBe("stop")
            expect(response.usage?.inputTokens).toBeGreaterThan(0)
            expect(response.usage?.outputTokens).toBeGreaterThan(0)
          }),
        120_000,
      )
    }
    recorded.effect.with(
      "Qwen 3.8 Flash reads image bytes",
      { tags: ["image"] },
      () =>
        Effect.gen(function* () {
          const bytes = yield* Effect.promise(() =>
            Bun.file(new URL("../fixtures/media/restroom.png", import.meta.url)).bytes(),
          )
          const response = yield* generateResponse(
            ai.request({
              model: alibaba.model("qwen3.8-flash", { api: apiName[api] }),
              providerOptions: api === "messages" ? { thinking: { type: "disabled" } } : { enableThinking: false },
              messages: [
                Message.user([
                  { type: "text", text: "Read the three words in this image. Reply with only the words in order." },
                  { type: "media", media: Media.bytes(bytes, "image/png") },
                ]),
              ],
              maxTokens: 4096,
            }),
          )
          expect(response.text.toLowerCase()).toContain("jiggling restroom prison")
          expect(response.finish.reason).toBe("stop")
        }),
      120_000,
    )
    recorded.effect.with(
      "Qwen 3.8 Max obeys named tool choice",
      { tags: ["tool", "tool-choice"] },
      () =>
        Effect.gen(function* () {
          const response = yield* generateResponse(
            ai.request({
              model: alibaba.model("qwen3.8-max", { api: apiName[api] }),
              prompt: "Find the current weather in Paris.",
              providerOptions: api === "messages" ? { thinking: { type: "disabled" } } : { reasoningEffort: "none" },
              tools: [
                ToolDefinition.make({
                  name: "get_weather",
                  description: "Get weather in a city",
                  inputSchema: {
                    type: "object",
                    properties: { city: { type: "string", enum: ["Paris"] } },
                    required: ["city"],
                  },
                }),
              ],
              toolChoice: { type: "tool", name: "get_weather" },
              maxTokens: 4096,
            }),
          )
          expect(response.toolCalls).toMatchObject([{ name: "get_weather", input: { city: "Paris" } }])
          expect(response.finish.reason).toBe(api === "messages" ? "stop" : "tool-calls")
          if (api === "messages") expect(response.finish.raw).toBe("end_turn")
        }),
      120_000,
    )
  })
}

record("chat").effect.with(
  "Qwen 3.8 Max returns a JSON object",
  { tags: ["structured-output"] },
  () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: alibaba.model("qwen3.8-max", { api: "chat-completions" }),
          prompt: 'Return a JSON object with one key "city" set to the capital city of France.',
          providerOptions: { reasoningEffort: "none", responseFormat: { type: "json_object" } },
          maxTokens: 1024,
        }),
      )
      expect(JSON.parse(response.text)).toEqual({ city: "Paris" })
      expect(response.finish.reason).toBe("stop")
    }),
  120_000,
)

record("messages").effect.with(
  "Qwen 3.8 Max follows a JSON schema",
  { tags: ["structured-output"] },
  () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: alibaba.model("qwen3.8-max", { api: "messages" }),
          prompt: 'Return a JSON object with one key "city" set to the capital city of France.',
          providerOptions: {
            thinking: { type: "disabled" },
            outputConfig: {
              format: {
                type: "json_schema",
                schema: {
                  type: "object",
                  properties: { city: { type: "string" } },
                  required: ["city"],
                  additionalProperties: false,
                },
              },
            },
          },
          maxTokens: 1024,
        }),
      )
      expect(JSON.parse(response.text)).toEqual({ city: "Paris" })
      expect(response.finish.reason).toBe("stop")
    }),
  120_000,
)

const responses = record("responses")
responses.effect.with(
  "Qwen 3.8 Max continues a stored response",
  { tags: ["continuation", "storage"] },
  () =>
    Effect.gen(function* () {
      const first = yield* generateResponse(
        ai.request({
          model: alibaba.model("qwen3.8-max", { api: "responses" }),
          prompt: "Remember the password word apricot. Reply OK.",
          providerOptions: { store: true, reasoningEffort: "none" },
          maxTokens: 1024,
        }),
      )
      const id = first.events.find((event) => event.type === "finish")?.providerMetadata?.alibaba?.responseId
      expect(id).toBeString()
      if (typeof id !== "string") throw new Error("Missing Alibaba response ID")
      const second = yield* generateResponse(
        ai.request({
          model: alibaba.model("qwen3.8-max", { api: "responses" }),
          prompt: "What word did I ask you to remember? Reply with only the word.",
          providerOptions: { previousResponseId: id, store: true, reasoningEffort: "none" },
          maxTokens: 1024,
        }),
      )
      expect(second.text.toLowerCase()).toContain("apricot")
      expect(second.finish.reason).toBe("stop")
    }),
  120_000,
)

responses.effect.with(
  "Qwen 3.8 Max uses hosted web search and extraction",
  { tags: ["hosted-tool", "web-search", "web-extractor"] },
  () =>
    Effect.gen(function* () {
      const request = ai.request({
        model: alibaba.model("qwen3.8-max", { api: "responses" }),
        prompt:
          "Use web search to find Alibaba Cloud Model Studio's official documentation, then use web_extractor to read the page. Give a brief summary with the source URL.",
        tools: [Alibaba.webSearch(), Alibaba.webExtractor()],
        providerOptions: { reasoningEffort: "low", store: false },
        maxTokens: 4096,
      })
      const response = yield* generateResponse(request)
      expect(response.toolCalls).toEqual(
        expect.arrayContaining([
          expect.objectContaining({ name: "web_search", providerExecuted: true }),
          expect.objectContaining({ name: "web_extractor", providerExecuted: true }),
        ]),
      )
      expect(response.text.toLowerCase()).toContain("alibaba")
      expect(response.events.some((event) => event.type === "tool-result")).toBe(true)
      const replay = yield* compileRequest({
        ...request,
        messages: [...request.messages, response.message, Message.user("Summarize in one sentence.")],
      })
      expect(replay.body.input).toEqual(
        expect.arrayContaining([
          expect.objectContaining({ type: "web_search_call" }),
          expect.objectContaining({ type: "web_extractor_call" }),
        ]),
      )
    }),
  180_000,
)

responses.effect.with(
  "Qwen 3.8 Max uses hosted code interpreter",
  { tags: ["hosted-tool", "code-interpreter"] },
  () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: alibaba.model("qwen3.8-max", { api: "responses" }),
          prompt:
            "Use the code interpreter to compute the SHA-256 hash of the UTF-8 string hello (no newline). Reply with only the hash.",
          tools: [Alibaba.codeInterpreter()],
          providerOptions: { reasoningEffort: "low" },
          maxTokens: 4096,
        }),
      )
      expect(response.toolCalls).toEqual(
        expect.arrayContaining([expect.objectContaining({ name: "code_interpreter", providerExecuted: true })]),
      )
      expect(response.text).toContain("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
      expect(response.events.some((event) => event.type === "tool-result")).toBe(true)
    }),
  180_000,
)
