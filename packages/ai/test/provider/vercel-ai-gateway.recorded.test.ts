import { expect } from "bun:test"
import { Effect } from "effect"
import { ai, StreamEvent } from "../../src/effect.js"
import { isRetryable } from "../../src/provider-error.js"
import { VercelAIGateway } from "../../src/providers/vercel-ai-gateway.js"
import { recordedTests } from "../recorded-test.js"
import { expectWeatherToolLoop, goldenWeatherToolLoopRequest, runWeatherToolLoop } from "../recorded-scenarios.js"

const gateway = VercelAIGateway.vercelAIGateway({ apiKey: process.env.AI_GATEWAY_API_KEY ?? "fixture" })
const recorded = recordedTests({
  prefix: "vercel-native",
  provider: "vercel-ai-gateway",
  requires: ["AI_GATEWAY_API_KEY"],
})

for (const item of [
  {
    name: "messages Claude",
    model: gateway.model("anthropic/claude-sonnet-5.5", { api: "messages" }),
    options: { reasoningEffort: "low" },
    reasoning: false,
  },
  {
    name: "messages Gemini",
    model: gateway.model("google/gemini-3.8-flash", { api: "messages" }),
    options: { reasoningEffort: "low" },
    reasoning: true,
  },
  {
    name: "responses GPT",
    model: gateway.model("openai/gpt-6-luna", { api: "responses" }),
    options: { reasoningEffort: "low" },
    reasoning: false,
  },
  {
    name: "chat Muse",
    model: gateway.model("meta/muse-spark-1.3", { api: "chat-completions" }),
    options: { reasoningEffort: "low" },
    reasoning: false,
  },
  {
    name: "messages DeepSeek",
    model: gateway.model("deepseek/deepseek-v4.1-flash", { api: "messages" }),
    options: { reasoningEffort: "high" },
    reasoning: true,
  },
  {
    name: "responses Grok",
    model: gateway.model("spacexai/grok-4.7", { api: "responses" }),
    options: { reasoningEffort: "low" },
    reasoning: true,
  },
  {
    name: "chat Claude",
    model: gateway.model("anthropic/claude-sonnet-5.5", { api: "chat-completions" }),
    options: { reasoningEffort: "low" },
    reasoning: false,
  },
] as const) {
  recorded.effect(
    `continues ${item.name} reasoning and tools`,
    () =>
      Effect.gen(function* () {
        const events = yield* runWeatherToolLoop({
          ...goldenWeatherToolLoopRequest({
            model: item.model,
            maxTokens: 2048,
            temperature: false,
          }),
          providerOptions: item.options,
        })
        expectWeatherToolLoop(events)
        expect(
          events
            .filter((event) => event.type === "finish")
            .every((event) => event.providerMetadata?.gateway !== undefined),
        ).toBe(true)
        if (item.reasoning) expect(events.some((event) => event.type === "reasoning-end")).toBe(true)
      }),
    120_000,
  )
}

recorded.effect(
  "rejects invalid credentials without retryable classification",
  () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(
          ai.request({
            model: VercelAIGateway.vercelAIGateway({ apiKey: "invalid-gateway-key" }).model(
              "anthropic/claude-sonnet-5.5",
              {
                api: "messages",
              },
            ),
            prompt: "Hello",
            maxTokens: 32,
          }),
        )
        .pipe(Effect.flip)
      expect(error.reason.http?.status).toBe(401)
      expect(isRetryable(error)).toBe(false)
    }),
  30_000,
)

recorded.effect(
  "automatically caches distinct Claude system blocks",
  () =>
    Effect.gen(function* () {
      const request = ai.request({
        model: gateway.model("anthropic/claude-sonnet-5.5", { api: "messages" }),
        system: [
          {
            type: "text",
            text: Array.from(
              { length: 250 },
              (_, i) => `Rule ${i}: Preserve provider reasoning state and keep stable prompt prefixes intact.`,
            ).join("\n"),
          },
          { type: "text", text: "Reply with OK only." },
        ],
        prompt: "Confirm.",
        maxTokens: 32,
        providerOptions: { gateway: { only: ["anthropic"] } },
      })
      yield* ai.generate(request)
      const second = yield* ai.generate(request)
      expect(second.usage?.cacheReadInputTokens).toBeGreaterThan(0)
    }),
  60_000,
)
