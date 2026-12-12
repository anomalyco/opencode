import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, Message, ToolDefinition } from "../../src/effect.js"
import { OpenAI } from "../../src/providers/openai.js"
import { recordedTests } from "../recorded-test.js"
import { generateResponse } from "../lib/response.js"

const openai = OpenAI.openai({
  apiKey: process.env.OPENAI_API_KEY ?? "fixture",
})

const recorded = recordedTests({
  prefix: "openai-responses-persistent",
  provider: "openai",
  protocol: "openai-responses",
  requires: ["OPENAI_API_KEY"],
})

const getWeather = ToolDefinition.make({
  name: "get_weather",
  description: "Get the weather for a city.",
  inputSchema: {
    type: "object",
    properties: { city: { type: "string" } },
    required: ["city"],
    additionalProperties: false,
  },
})

const native = { experimental: { persistentReasoning: { deadline: "24h" } } }

describe("OpenAI Responses persistent reasoning recorded", () => {
  recorded.effect(
    "calls a function tool and replays the timing items in the follow-up",
    () =>
      Effect.gen(function* () {
        const model = openai.model("gpt-6.3-astra")
        const tools = [getWeather]
        const question = Message.user(
          "What's the weather in Paris? Call get_weather, then answer in one short sentence.",
        )
        const first = yield* generateResponse(ai.request({ model, messages: [question], tools, native }))

        const deadline = first.events.find(
          (event) => event.type === "tool-result" && event.name === "reasoning_deadline",
        )
        expect(deadline).toMatchObject({
          providerExecuted: true,
          result: { type: "json", value: { reason: "activated" } },
        })
        const call = first.toolCalls.find((part) => part.name === "get_weather")
        expect(call?.input).toEqual({ city: "Paris" })
        if (!call) return

        const second = yield* generateResponse(
          ai.request({
            model,
            messages: [
              question,
              first.message,
              Message.tool({ id: call.id, name: call.name, result: "Sunny, 21C", resultType: "text" }),
            ],
            tools,
            native,
          }),
        )
        expect(second.text).toContain("21")
      }),
    { timeout: 120_000 },
  )
})
