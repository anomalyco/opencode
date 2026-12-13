import { describe, expect } from "bun:test"
import { Effect, Schema } from "effect"
import { ai, Message, TextPart, tool, ToolCallPart } from "../src/effect.js"
import { AnthropicMessages } from "../src/protocols/anthropic-messages.js"
import * as OpenAIResponses from "../src/protocols/openai-responses.js"
import { Auth } from "../src/route/auth.js"
import { OpenAI } from "../src/providers/openai.js"
import { compileRequest } from "../src/route/client.js"
import { normalizeToolHistory } from "../src/tool-history.js"
import { it } from "./lib/effect.js"
import { fixedResponse } from "./lib/http.js"
import { languageModel } from "./lib/model.js"
import { generateResponse } from "./lib/response.js"
import { sseEvents } from "./lib/sse.js"

// The JSON a body sends, without undefined fields.
const wire = (body: unknown) => JSON.parse(JSON.stringify(body))

// Wire data from the live probes in the async tools research (gpt-6-luna and claude-haiku-5-5, 2026-12-10).
const openai = (async: boolean) =>
  languageModel({
    id: async ? "gpt-6-luna" : "gpt-5.6",
    provider: "openai",
    api: OpenAIResponses.api.with({
      baseURL: "https://api.openai.test/v1/",
      auth: Auth.bearer("test"),
      metadataKey: "openai",
      options: { native: { store: false } },
    }),
    capabilities: async ? { tools: { async: true } } : undefined,
  })

const anthropic = (async: boolean) =>
  languageModel({
    id: async ? "claude-haiku-5-5" : "claude-sonnet-4-6",
    provider: "anthropic",
    api: AnthropicMessages.api.with({
      baseURL: "https://api.anthropic.test/v1/",
      auth: Auth.header("x-api-key", "test"),
    }),
    capabilities: async ? { tools: { async: true } } : undefined,
  })

const getWeather = tool({
  name: "get_weather",
  description: "Read a demo weather snapshot for a city.",
  input: Schema.Struct({ city: Schema.String }),
  async: true,
})

const weatherCall = ToolCallPart.make({
  id: "call_ed2f",
  name: "get_weather",
  input: { city: "Paris" },
  native: { openai: { itemId: "fc_1", async: true } },
})

const weatherMessages = [
  Message.user("Check the weather for Paris. Meanwhile, list three essentials for any city trip."),
  Message.assistant([weatherCall]),
  Message.tool({ id: "call_ed2f", name: "get_weather", result: "Started.", resultType: "text", running: true }),
  Message.user("Also, what should I wear?"),
  Message.assistant("Layers. The weather lookup is still running."),
  Message.tool({ id: "call_ed2f", name: "get_weather", result: { city: "Paris", temperature_c: 22 } }),
]

describe("async tools", () => {
  it.effect(
    "OpenAI Responses sends async tools, keeps async on replayed calls and leaves running calls unanswered",
    () =>
      Effect.gen(function* () {
        const prepared = yield* compileRequest(
          ai.request({ model: openai(true), tools: [getWeather], messages: weatherMessages }),
        )
        const body = wire(prepared.body) as { tools: unknown[]; input: unknown[] }

        expect(body.tools).toEqual([expect.objectContaining({ type: "function", name: "get_weather", async: true })])
        expect(body.input.slice(1)).toEqual([
          {
            type: "function_call",
            id: "fc_1",
            call_id: "call_ed2f",
            name: "get_weather",
            arguments: '{"city":"Paris"}',
            status: "completed",
            async: true,
          },
          expect.objectContaining({ role: "user" }),
          expect.objectContaining({ role: "assistant" }),
          { type: "function_call_output", call_id: "call_ed2f", output: '{"city":"Paris","temperature_c":22}' },
        ])
      }),
  )

  it.effect("folds async calls into ordinary ones on models without async tools", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({ model: openai(false), tools: [getWeather], messages: weatherMessages }),
      )
      const body = wire(prepared.body) as { tools: unknown[]; input: unknown[] }

      expect(body.tools).toEqual([expect.not.objectContaining({ async: true })])
      expect(body.input.slice(1, 3)).toEqual([
        expect.not.objectContaining({ async: true }),
        { type: "function_call_output", call_id: "call_ed2f", output: '{"city":"Paris","temperature_c":22}' },
      ])
      expect(body.input).toHaveLength(5)
    }),
  )

  it.effect("folds async tools on Anthropic Messages, even for a model that claims them", () =>
    Effect.gen(function* () {
      const runTests = tool({
        name: "run_tests",
        description: "Run the test suite.",
        input: Schema.Struct({}),
        async: true,
      })
      const messages = [
        Message.user("Run the tests and tell me what failed."),
        Message.assistant([ToolCallPart.make({ id: "toolu_01", name: "run_tests", input: {} })]),
        Message.tool({
          id: "toolu_01",
          name: "run_tests",
          result: "Started job 12. The tests are still running.",
          resultType: "text",
          running: true,
        }),
        Message.assistant([
          TextPart.make("The test run has started as job 12 and is still going. I'll wait for it to finish."),
          ToolCallPart.make({ id: "toolu_02", name: "wait", input: {} }),
        ]),
        Message.tool({ id: "toolu_02", name: "wait", result: "A result arrived.", resultType: "text" }),
        Message.tool({
          id: "toolu_01",
          name: "run_tests",
          result: "Job 12: 227 passed, 1 failed: test_login",
          resultType: "text",
        }),
      ]
      // models.dev flags Claude models async, but Anthropic Messages doesn't lower async tools yet, so history folds.
      const prepared = yield* compileRequest(ai.request({ model: anthropic(true), tools: [runTests], messages }))
      const body = wire(prepared.body) as { tools: unknown[]; messages: Array<{ role: string; content: unknown }> }

      expect(body.tools.map((tool) => (tool as { name: string }).name)).toEqual(["run_tests"])
      expect(body.messages[2].content).toEqual([
        { type: "tool_result", tool_use_id: "toolu_01", content: "Job 12: 227 passed, 1 failed: test_login" },
      ])
      expect(body.messages[4].content).toEqual([
        {
          type: "tool_result",
          tool_use_id: "toolu_02",
          content: "A result arrived.",
          cache_control: { type: "ephemeral" },
        },
      ])
    }),
  )

  it.effect("marks a running call from another provider async on OpenAI Responses", () =>
    Effect.gen(function* () {
      const messages = [
        weatherMessages[0],
        Message.assistant([ToolCallPart.make({ id: "toolu_01", name: "get_weather", input: { city: "Paris" } })]),
        Message.tool({ id: "toolu_01", name: "get_weather", result: "Started.", resultType: "text", running: true }),
      ]
      const prepared = yield* compileRequest(ai.request({ model: openai(true), tools: [getWeather], messages }))
      const body = wire(prepared.body) as { input: unknown[] }

      expect(body.input.slice(1)).toEqual([expect.objectContaining({ call_id: "toolu_01", async: true })])
    }),
  )

  it.effect("joins the assistant messages a folded late result separated", () =>
    Effect.gen(function* () {
      const messages = [
        Message.user("Check the weather for Paris. Meanwhile, list three essentials for any city trip."),
        Message.assistant([ToolCallPart.make({ id: "toolu_01", name: "get_weather", input: { city: "Paris" } })]),
        Message.tool({ id: "toolu_01", name: "get_weather", result: "Started.", resultType: "text", running: true }),
        Message.assistant("Passport, charger, comfortable shoes."),
        Message.tool({ id: "toolu_01", name: "get_weather", result: "22°C and clear", resultType: "text" }),
        Message.assistant("Paris is 22°C and clear."),
      ]
      const prepared = yield* compileRequest(ai.request({ model: anthropic(false), tools: [getWeather], messages }))
      const body = wire(prepared.body) as { messages: Array<{ role: string; content: unknown }> }

      expect(body.messages.map((message) => message.role)).toEqual(["user", "assistant", "user", "assistant"])
      expect(body.messages[3].content).toEqual([
        { type: "text", text: "Passport, charger, comfortable shoes." },
        expect.objectContaining({ type: "text", text: "Paris is 22°C and clear." }),
      ])
    }),
  )

  it.effect("keeps the async flag of a streamed OpenAI call for replay", () =>
    Effect.gen(function* () {
      const item = {
        type: "function_call",
        id: "fc_1",
        call_id: "call_ed2f",
        name: "get_weather",
        arguments: '{"city":"Paris"}',
        status: "completed",
        async: true,
      }
      const response = yield* generateResponse(
        ai.request({ model: openai(true), tools: [getWeather], prompt: "Check the weather for Paris." }),
      ).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "response.created", response: { id: "resp_1" } },
              {
                type: "response.output_item.added",
                output_index: 0,
                item: { ...item, arguments: "", status: "in_progress" },
              },
              { type: "response.function_call_arguments.delta", item_id: "fc_1", delta: '{"city":"Paris"}' },
              { type: "response.output_item.done", output_index: 0, item },
              { type: "response.completed", response: { id: "resp_1", status: "completed" } },
            ),
          ),
        ),
      )

      expect(response.toolCalls).toEqual([
        expect.objectContaining({ id: "call_ed2f", native: { openai: { itemId: "fc_1", async: true } } }),
      ])
    }),
  )

  it.effect("accepts a running result and a later final result without adding a missing one", () =>
    Effect.sync(() => {
      expect(normalizeToolHistory(weatherMessages)).toBe(weatherMessages)
    }),
  )

  it.effect("the bundled catalog marks GPT-6 on OpenAI Responses as taking async tools", () =>
    Effect.sync(() => {
      const provider = OpenAI.openai({ apiKey: "test" })
      expect(provider.model("gpt-6-luna").capabilities?.tools?.async).toBe(true)
      expect(provider.model("gpt-5.6").capabilities?.tools?.async).toBeUndefined()
    }),
  )
})
