import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, StreamEvent, Message, ToolRuntime } from "../../src/effect.js"
import * as OpenAICompatible from "../../src/providers/openai-compatible.js"
import { compileRequest } from "../../src/route/client.js"
import { recordedTests } from "../recorded-test.js"
import { weatherRuntimeTool } from "../recorded-scenarios.js"
import { generateResponse } from "../lib/response.js"

const model = OpenAICompatible.openaiCompatible({
  provider: "google",
  baseURL: "https://generativelanguage.googleapis.com/v1beta/openai",
  apiKey: process.env.GOOGLE_GENERATIVE_AI_API_KEY ?? "fixture",
}).model("gemini-3.8-flash")

const recorded = recordedTests({
  prefix: "openai-compatible-chat",
  provider: "google",
  protocol: "openai-chat",
  requires: ["GOOGLE_GENERATIVE_AI_API_KEY"],
  tags: ["tool", "tool-loop", "continuation"],
  metadata: { model: model.id },
})

describe("Gemini OpenAI-compatible Chat recorded", () => {
  recorded.effect.with(
    "replays thought signatures through a parallel tool loop",
    { cassette: "openai-compatible-chat/gemini-parallel-tool-signatures" },
    () =>
      Effect.gen(function* () {
        const tools = [weatherRuntimeTool]
        const request = ai.request({
          model,
          system: "Call get_weather for every requested city in parallel, then answer in one short sentence.",
          prompt: "What is the weather in Paris and in Tokyo?",
          tools,
          cache: "none",
        })
        const first = yield* generateResponse(request)
        const calls = first.events.filter((event) => event.type === "tool-call")
        expect(calls.map((call) => call.input)).toEqual([{ city: "Paris" }, { city: "Tokyo" }])
        const extraContent = calls[0]?.providerMetadata?.google?.extraContent
        expect(extraContent).toEqual({ google: { thought_signature: expect.any(String) } })

        const results = yield* Effect.forEach(calls, (call) => ToolRuntime.dispatch(tools, call))
        const continuation = {
          ...request,
          messages: [
            ...request.messages,
            first.message,
            ...calls.map((call, index) =>
              Message.tool({ id: call.id, name: call.name, result: results[index]!.result }),
            ),
          ],
        }
        const prepared = yield* compileRequest(continuation)
        const assistant = prepared.body.messages.find((message) => message.role === "assistant")
        expect(assistant?.role === "assistant" ? assistant.tool_calls?.[0]?.extra_content : undefined).toEqual(
          extraContent,
        )

        const second = yield* generateResponse(continuation)
        expect(second.events.filter((event) => event.type === "tool-call")).toHaveLength(0)
        expect(second.text).toMatch(/Paris/)
        expect(second.text).toMatch(/Tokyo/)
      }),
    60_000,
  )
})
