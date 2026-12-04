import { describe, expect } from "bun:test"
import { Effect, Schema } from "effect"
import { HttpClientRequest } from "effect/http"
import { ai, LanguageModel, StreamEvent, Message, ToolDefinition } from "../../src/effect.js"
import { GoogleInteractions } from "../../src/protocols/google-interactions.js"
import { Google } from "../../src/providers/google.js"
import { Auth } from "../../src/route/auth.js"
import { RequestExecutor } from "../../src/route/executor.js"
import { compileRequest } from "../../src/testing.js"
import { recordedTests } from "../recorded-test.js"
import { weatherTool, weatherToolName } from "../recorded-scenarios.js"
import { generateResponse } from "../lib/response.js"

const model = Google.google({ apiKey: process.env.GEMINI_API_KEY ?? "fixture" }).model("gemini-3.8-flash", {
  api: "interactions",
})
const recorded = recordedTests({
  prefix: "google-interactions",
  provider: "google",
  protocol: "google-interactions",
  requires: ["GEMINI_API_KEY"],
})
const InteractionMetadata = Schema.Struct({ interactionId: Schema.String })
const updating = LanguageModel.make({
  id: "gemini-4-neon",
  provider: "google",
  api: GoogleInteractions.api.with({
    baseURL: GoogleInteractions.DEFAULT_BASE_URL,
    auth: Auth.header("x-goog-api-key", process.env.GEMINI_API_KEY ?? "fixture"),
    metadataKey: "google",
  }),
  capabilities: { systemUpdates: true, tools: { updates: ["add", "remove", "replace"] } },
})
const forecastTool = ToolDefinition.make({
  name: "get_forecast",
  description: "Get the weather forecast for a city.",
  inputSchema: {
    type: "object",
    properties: { city: { type: "string" }, days: { type: "integer" } },
    required: ["city", "days"],
    additionalProperties: false,
  },
})

describe("Google Interactions recorded", () => {
  recorded.effect("streams text and reports usage", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model,
          prompt: "Reply with exactly one word: hello",
          maxTokens: 2048,
          providerOptions: { thinkingLevel: "low" },
        }),
      )

      expect(response.text.trim().toLowerCase()).toBe("hello")
      expect(response.events.some((event) => event.type === "text-delta")).toBe(true)
      expect(response.finish.reason).toBe("stop")
      expect(response.events.filter((event) => event.type === "finish")).toHaveLength(1)
      expect(response.usage?.inputTokens).toBeGreaterThan(0)
      expect(response.usage?.contextTokens).toBeGreaterThan(0)
      expect(response.usage?.providerMetadata?.google).toMatchObject({ total_input_tokens: expect.any(Number) })
    }),
  )

  recorded.effect(
    "streams reasoning and retains thought signatures",
    () =>
      Effect.gen(function* () {
        const response = yield* generateResponse(
          ai.request({
            model,
            prompt:
              "Find the smallest positive integer that leaves remainder 1 modulo 7, 2 modulo 9, and 3 modulo 11. Explain briefly.",
            maxTokens: 4096,
            providerOptions: { thinkingLevel: "high", thinkingSummaries: "auto" },
          }),
        )

        expect(response.reasoning.length).toBeGreaterThan(0)
        expect(response.events.some((event) => event.type === "reasoning-delta")).toBe(true)
        expect(response.events.filter((event) => event.type === "reasoning-end")).toEqual(
          expect.arrayContaining([
            expect.objectContaining({
              providerMetadata: { google: { interactionSignature: expect.any(String) } },
            }),
          ]),
        )
        expect(response.text.length).toBeGreaterThan(0)
        expect(response.finish.reason).toBe("stop")
      }),
    120_000,
  )

  recorded.effect(
    "replays native tool results and signatures statelessly",
    () =>
      Effect.gen(function* () {
        const request = ai.request({
          model,
          system: "Use get_weather for weather questions. Answer concisely after receiving the result.",
          prompt: "What is the weather in Paris?",
          tools: [weatherTool],
          toolChoice: { type: "tool", name: weatherTool.name },
          maxTokens: 2048,
          providerOptions: { thinkingLevel: "low", thinkingSummaries: "auto" },
        })
        const first = yield* generateResponse(request)

        expect(first.toolCalls).toHaveLength(1)
        expect(first.events.some((event) => event.type === "tool-input-delta")).toBe(true)
        expect(first.finish.reason).toBe("tool-calls")
        const call = first.toolCalls[0]
        if (!call) throw new Error("Missing recorded weather tool call")
        expect(call.name).toBe(weatherTool.name)
        expect(call.input).toEqual({ city: "Paris" })
        expect(call.providerMetadata?.google).toHaveProperty("interactionSignature")
        const second = yield* generateResponse(
          ai.request({
            model,
            system: request.system,
            tools: [weatherTool],
            toolChoice: "none",
            maxTokens: 2048,
            providerOptions: { thinkingLevel: "low", thinkingSummaries: "auto" },
            messages: [
              ...request.messages,
              first.message,
              Message.tool({ id: call.id, name: call.name, result: { temperature: 22, condition: "sunny" } }),
            ],
          }),
        )

        expect(second.text.toLowerCase()).toContain("sunny")
        expect(second.text).toContain("22")
        expect(second.toolCalls).toHaveLength(0)
        expect(second.finish.reason).toBe("stop")
      }),
    120_000,
  )

  recorded.effect(
    "continues tool results with previous interaction id",
    () =>
      Effect.gen(function* () {
        const request = ai.request({
          model,
          system: "Use get_weather for weather questions. Answer concisely after receiving the result.",
          prompt: "What is the weather in Paris?",
          tools: [weatherTool],
          toolChoice: "required",
          maxTokens: 2048,
          providerOptions: { thinkingLevel: "low", store: true },
        })
        const first = yield* generateResponse(request)
        const metadata = yield* Schema.decodeUnknownEffect(InteractionMetadata)(
          first.events.find((event) => event.type === "finish")?.providerMetadata?.google,
        )
        const executor = yield* RequestExecutor.Service
        const cleanup = executor
          .execute(
            HttpClientRequest.delete(
              `https://generativelanguage.googleapis.com/v1beta/interactions/${metadata.interactionId}`,
            ).pipe(HttpClientRequest.setHeader("x-goog-api-key", process.env.GEMINI_API_KEY ?? "fixture")),
          )
          .pipe(Effect.orDie)

        yield* Effect.gen(function* () {
          expect(first.toolCalls).toHaveLength(1)
          const call = first.toolCalls[0]
          if (!call) throw new Error("Missing recorded weather tool call")
          const second = yield* generateResponse(
            ai.request({
              model,
              system: request.system,
              tools: [weatherTool],
              toolChoice: "none",
              maxTokens: 2048,
              providerOptions: { thinkingLevel: "low", previousInteractionId: metadata.interactionId, store: false },
              messages: [
                Message.tool({ id: call.id, name: call.name, result: { temperature: 22, condition: "sunny" } }),
              ],
            }),
          )

          expect(second.text.toLowerCase()).toContain("sunny")
          expect(second.text).toContain("22")
          expect(second.toolCalls).toHaveLength(0)
          expect(second.finish.reason).toBe("stop")
        }).pipe(Effect.ensuring(cleanup))
      }),
    120_000,
  )
  recorded.effect(
    "sends system and tool updates mid tool loop and at the next user turn",
    () =>
      Effect.gen(function* () {
        const system = "Use the weather tools for weather questions. Answer concisely after receiving a result."
        const options = { maxTokens: 2048, providerOptions: { thinkingLevel: "low" } } as const
        const request = ai.request({
          model: updating,
          system,
          prompt: "What is the weather in Paris?",
          tools: [weatherTool],
          toolChoice: { type: "tool", name: weatherToolName },
          ...options,
        })
        const first = yield* generateResponse(request)
        const call = first.toolCalls[0]
        if (!call) throw new Error("Missing recorded weather tool call")

        const loop = ai.request({
          model: updating,
          system,
          tools: [weatherTool],
          ...options,
          messages: [
            ...request.messages,
            first.message,
            Message.tool({ id: call.id, name: call.name, result: { temperature: 22, condition: "sunny" } }),
            Message.system("Reply only in French."),
            Message.tools({ add: [forecastTool], remove: [weatherToolName] }),
          ],
        })
        const compiled = yield* compileRequest(loop)
        expect(compiled.body.tools?.map((tool) => tool.name)).toEqual([weatherToolName])
        expect(compiled.body.input?.slice(-3)).toEqual([
          { type: "model_output", content: [{ type: "text", text: "…" }] },
          {
            type: "system_input",
            content: [{ type: "text", text: "Reply only in French." }],
            removed_tools: [{ type: "function", name: weatherToolName }],
            added_tools: [
              {
                type: "function",
                name: forecastTool.name,
                description: forecastTool.description,
                parameters: forecastTool.inputSchema,
              },
            ],
          },
          { type: "user_input", content: [{ type: "text", text: "Continue." }] },
        ])
        const second = yield* generateResponse(loop)
        expect(second.text).toContain("22")
        expect(second.text.toLowerCase()).toMatch(/soleil|ensoleill/)
        expect(second.finish.reason).toBe("stop")

        const third = yield* generateResponse(
          ai.request({
            model: updating,
            system,
            tools: [weatherTool],
            ...options,
            messages: [
              ...loop.messages,
              second.message,
              Message.system("End every reply with ZEBRA-42."),
              Message.user("And the forecast for the next 3 days?"),
            ],
          }),
        )
        expect(third.toolCalls.map((part) => part.name)).toEqual([forecastTool.name])
      }),
    120_000,
  )
})
