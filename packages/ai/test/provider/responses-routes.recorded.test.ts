import { expect } from "bun:test"
import { Effect, Schema } from "effect"
import { ai, StreamEvent } from "../../src/effect.js"
import { DigitalOcean } from "../../src/providers/digitalocean.js"
import { OpenRouter } from "../../src/providers/openrouter.js"
import { Venice } from "../../src/providers/venice.js"
import { toDefinitions, tool } from "../../src/tool.js"
import { expectWeatherToolLoop, runWeatherToolLoop, weatherToolLoopRequest } from "../recorded-scenarios.js"
import { recordedTests } from "../recorded-test.js"
import { generateResponse } from "../lib/response.js"
import { languageModel } from "../lib/model.js"

const run = toDefinitions([
  tool({
    name: "run",
    description: "Run a Python snippet.",
    input: Schema.Struct({ code: Schema.String }),
    output: Schema.String,
    freeform: { type: "text" },
  }),
])

for (const item of [
  {
    provider: "openrouter",
    env: "OPENROUTER_API_KEY",
    model: OpenRouter.openrouter({ apiKey: process.env.OPENROUTER_API_KEY ?? "fixture" }).model("openai/gpt-5.4-mini", {
      api: "responses",
    }),
  },
  {
    provider: "digitalocean",
    env: "DIGITAL_OCEAN_OFFICIAL_API_KEY",
    model: DigitalOcean.digitalocean({ apiKey: process.env.DIGITAL_OCEAN_OFFICIAL_API_KEY ?? "fixture" }).model(
      "openai-gpt-5.4-mini",
      { api: "responses" },
    ),
  },
  {
    provider: "venice",
    env: "VENICE_API_KEY",
    model: Venice.venice({ apiKey: process.env.VENICE_API_KEY ?? "fixture" }).model("openai-gpt-54-mini", {
      api: "responses",
    }),
  },
]) {
  const recorded = recordedTests({
    prefix: `${item.provider}-responses`,
    provider: item.provider,
    protocol: "open-responses",
    requires: [item.env],
    metadata: { model: item.model.id },
  })

  recorded.effect.with("streams text", { tags: ["text", "usage"] }, () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({ model: item.model, prompt: "Reply exactly: OK", maxTokens: 64 }),
      )
      expect(response.text.trim()).toMatch(/^OK\.?$/)
      expect(response.events.some((event) => event.type === "text-delta")).toBe(true)
      expect(response.finish.reason).toBe("stop")
      expect(response.usage.outputTokens).toBeGreaterThan(0)
    }),
  )

  recorded.effect.with("continues a tool call", { tags: ["tool", "tool-loop"] }, () =>
    Effect.gen(function* () {
      const events = yield* runWeatherToolLoop(
        weatherToolLoopRequest({
          model: item.model,
          maxTokens: 256,
          temperature: false,
        }),
      )
      expectWeatherToolLoop(events)
    }),
  )

  recorded.effect.with("calls a freeform text tool", { tags: ["tool", "freeform"] }, () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: languageModel({ ...item.model, capabilities: { tools: { freeform: ["text"] } } }),
          prompt: "Use the run tool to execute exactly this code: print(1)",
          tools: run,
          toolChoice: "required",
          maxTokens: 256,
        }),
      )
      expect(response.toolCalls).toMatchObject([{ name: "run", input: { code: expect.stringContaining("print(1)") } }])
      expect(response.toolCalls[0]?.native).toMatchObject({ [item.provider]: { custom: true } })
      expect(response.finish.reason).toBe("tool-calls")
    }),
  )
}
