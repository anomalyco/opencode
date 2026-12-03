import { expect } from "bun:test"
import { Effect } from "effect"
import { ai, StreamEvent, SystemPart } from "../../src/effect.js"
import { Cohere } from "../../src/providers/cohere.js"
import { expectWeatherToolLoop, goldenWeatherToolLoopRequest, runWeatherToolLoop } from "../recorded-scenarios.js"
import { recordedTests } from "../recorded-test.js"
import { generateResponse } from "../lib/response.js"

const recorded = recordedTests({ prefix: "cohere", provider: "cohere", requires: ["COHERE_API_KEY"] })
const cohere = Cohere.cohere({ apiKey: process.env.COHERE_API_KEY ?? "fixture" })

recorded.effect(
  "streams native text and usage",
  () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: cohere.model("command-a-03-2025"),
          prompt: "Reply exactly: OK",
          maxTokens: 64,
        }),
      )
      expect(response.text.trim()).toMatch(/^OK\.?$/)
      expect(response.usage.inputTokens).toBeGreaterThan(0)
      expect(response.usage.outputTokens).toBeGreaterThan(0)
      expect(response.finish).toEqual({ reason: "stop", raw: "COMPLETE" })
      expect(response.usage.providerMetadata?.cohere?.billed_units).toBeDefined()
    }),
  60_000,
)

recorded.effect(
  "streams native thinking with a budget",
  () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: cohere.model("command-a-reasoning-08-2025"),
          prompt: "What is 17 times 23? Answer briefly.",
          providerOptions: { thinking: { type: "enabled", tokenBudget: 128 } },
          maxTokens: 2048,
        }),
      )
      expect(response.reasoning.length).toBeGreaterThan(0)
      expect(response.text).toContain("391")
      expect(response.usage.reasoningTokens).toBeGreaterThan(0)
      expect(response.usage.reasoningTokens).toBeLessThanOrEqual(128)
      expect(response.events.filter((event) => event.type === "finish")).toHaveLength(1)
    }),
  60_000,
)

recorded.effect(
  "continues a native tool call",
  () =>
    Effect.gen(function* () {
      const events = yield* runWeatherToolLoop({
        ...goldenWeatherToolLoopRequest({
          model: cohere.model("command-a-plus-05-2026"),
          maxTokens: 2048,
          temperature: false,
        }),
        system: [
          SystemPart.make("Use the get_weather tool exactly once."),
          SystemPart.make("After the tool result, reply exactly: Paris is sunny."),
        ],
      })
      expectWeatherToolLoop(events)
      expect(events.some((event) => event.type === "tool-input-delta")).toBe(true)
    }),
  60_000,
)

recorded.effect(
  "streams compatible chat reasoning",
  () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: cohere.model("command-a-reasoning-08-2025", { api: "chat-completions" }),
          prompt: "What is 17 times 23? Answer briefly.",
          providerOptions: { reasoningEffort: "high" },
          maxTokens: 2048,
        }),
      )
      expect(response.reasoning.length).toBeGreaterThan(0)
      expect(response.text).toContain("391")
      expect(response.events.find((event) => event.type === "finish")?.reason).toBe("stop")
      expect(response.usage.inputTokens).toBeGreaterThan(0)
      expect(response.usage.reasoningTokens).toBeGreaterThan(0)
    }),
  60_000,
)
