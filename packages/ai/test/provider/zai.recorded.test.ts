import { expect } from "bun:test"
import { Effect } from "effect"
import { ai, StreamEvent, Message, ToolDefinition } from "../../src/effect.js"
import { type LLMResponse } from "../../src/schema/index.js"
import { ZAI } from "../../src/providers.js"
import { compileRequest } from "../../src/route/client.js"
import { recordedTests } from "../recorded-test.js"
import { generateResponse } from "../lib/response.js"

const apiKey = process.env.ZAI_API_KEY ?? "fixture"
const recorded = recordedTests({ prefix: "zai-chat", provider: "zai", protocol: "zai-chat", requires: ["ZAI_API_KEY"] })
const weather = ToolDefinition.make({
  name: "get_weather",
  description: "Get the current weather in a city",
  inputSchema: {
    type: "object",
    properties: { city: { type: "string", enum: ["Paris"] } },
    required: ["city"],
    additionalProperties: false,
  },
})

for (const effort of [undefined, "low", "high", "max"] as const) {
  recorded.effect.with(
    `GLM 5.3 streams ${effort ?? "default"} effort`,
    { tags: ["text", "reasoning", "usage"] },
    () =>
      Effect.gen(function* () {
        const request = ai.request({
          model: ZAI.configure({ apiKey, providerOptions: { reasoningEffort: effort } }).model("glm-5.3"),
          prompt: "What is 173 multiplied by 219? Reply with only the final integer.",
          maxTokens: 4096,
        })
        const compiled = yield* compileRequest(request)
        expect(compiled.body.thinking).toBeUndefined()
        expect(compiled.body.reasoning_effort).toBe(effort)
        const response = yield* generateResponse(request)
        expect(response.text.replaceAll(",", "")).toContain("37887")
        expect(response.reasoning.length).toBeGreaterThan(0)
        expect(response.finish.reason).toBe("stop")
        expectUsage(response)
      }),
    120_000,
  )
}

recorded.effect.with(
  "GLM 5.3 preserves reasoning through a tool loop and follow-up",
  { tags: ["tool", "tool-loop", "reasoning", "continuation"] },
  () =>
    Effect.gen(function* () {
      const request = ai.request({
        model: ZAI.configure({
          apiKey,
          providerOptions: { reasoningEffort: "high", thinking: { type: "enabled", clear_thinking: false } },
        }).chat("glm-5.3"),
        prompt:
          "We have a budget of 38000 dollars for 219 trips costing 173 dollars each. Calculate whether that is affordable. If it is, use get_weather to look up the current weather in Paris. After receiving the result, report the weather in one short sentence.",
        tools: [weather],
        maxTokens: 4096,
      })
      const first = yield* generateResponse(request)
      expect(first.toolCalls).toMatchObject([{ name: "get_weather", input: { city: "Paris" } }])
      expect(first.finish.reason).toBe("tool-calls")
      expect(first.reasoning.length).toBeGreaterThan(0)
      expect(first.events.some((event) => event.type === "tool-input-delta")).toBe(true)
      expectUsage(first)
      const continuation = {
        ...request,
        messages: [
          ...request.messages,
          first.message,
          ...first.toolCalls.map((call) =>
            Message.tool({ id: call.id, name: call.name, result: { condition: "sunny", temperature: "18C" } }),
          ),
        ],
      }
      const compiled = yield* compileRequest(continuation)
      expect(compiled.body.messages).toEqual(
        expect.arrayContaining([expect.objectContaining({ role: "assistant", reasoning_content: first.reasoning })]),
      )
      const second = yield* generateResponse(continuation)
      expect(second.text.toLowerCase()).toContain("sunny")
      expect(second.toolCalls).toHaveLength(0)
      expect(second.finish.reason).toBe("stop")
      expectUsage(second)
      const followUp = {
        ...continuation,
        messages: [
          ...continuation.messages,
          second.message,
          Message.user("What temperature did the tool report? Reply with only the temperature."),
        ],
      }
      const replay = yield* compileRequest(followUp)
      expect(replay.body.messages).toEqual(
        expect.arrayContaining(
          [first, second].map((response) =>
            expect.objectContaining({ role: "assistant", reasoning_content: response.reasoning }),
          ),
        ),
      )
      const third = yield* generateResponse(followUp)
      expect(third.text).toContain("18")
      expect(third.toolCalls).toHaveLength(0)
      expect(third.finish.reason).toBe("stop")
      expectUsage(third)
    }),
  180_000,
)

function expectUsage(response: LLMResponse) {
  expect(response.usage?.inputTokens).toBeGreaterThan(0)
  expect(response.usage?.outputTokens).toBeGreaterThan(0)
  expect(response.events.filter((event) => event.type === "finish")).toHaveLength(1)
}
