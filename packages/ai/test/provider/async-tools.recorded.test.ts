import { describe, expect } from "bun:test"
import { Effect, Schema, Stream } from "effect"
import { ai, type LanguageModel, Message, tool, type TextRequest, type ToolCallPart } from "../../src/effect.js"
import * as OpenAI from "../../src/providers/openai.js"
import { compileRequest } from "../../src/route/client.js"
import { recordedTests } from "../recorded-test.js"

// Live async tool calls through the package on OpenAI Responses: GPT-6 Luna takes them, GPT-5.6 doesn't. The bundled
// catalog doesn't carry `tools.async` yet, so the async model sets it.
const openai = OpenAI.openai({ apiKey: process.env.OPENAI_API_KEY ?? "fixture" })
const base = openai.model("gpt-6-luna")
const model = { ...base, capabilities: { ...base.capabilities, tools: { ...base.capabilities?.tools, async: true } } }
const ordinary = openai.model("gpt-5.6")
const native = { reasoningEffort: "low" } as const

const recorded = recordedTests({
  prefix: "openai-responses-async-tools",
  provider: "openai",
  protocol: "openai-responses",
  requires: ["OPENAI_API_KEY"],
})

const system =
  "Start the weather lookup and answer the independent question without waiting for it. Use the weather result " +
  "only once it arrives, and never invent it. While a lookup is running and you have nothing else to do, wait for it."
const prompt = "Check the weather for Paris. Meanwhile, list three essentials for any city trip, one line each."
const RESULT = "Paris: 22°C and clear"

const weather = tool({
  name: "get_weather",
  description: "Read a weather snapshot for a city. Slow: the result arrives later.",
  input: Schema.Struct({ city: Schema.String }),
  async: true,
})

const calls = (message: Message) => Message.toolCalls(message)

// Each of a step's calls gets a running result.
const running = (step: Message): ReadonlyArray<Message> =>
  calls(step).map((call) =>
    Message.tool({
      id: call.id,
      name: call.name,
      result: "Started job 7. The lookup is still running.",
      resultType: "text",
      running: true,
    }),
  )

const late = (call: ToolCallPart) => Message.tool({ id: call.id, name: call.name, result: RESULT, resultType: "text" })

const request = (messages: ReadonlyArray<Message>, target: LanguageModel = model) =>
  ai.request({ model: target, system, messages, tools: [weather], maxTokens: 2048, native })

const bodyOf = (input: TextRequest) =>
  compileRequest(input).pipe(Effect.map((compiled) => JSON.parse(JSON.stringify(compiled.body))))

// Steps 1 and 2: the model calls the async tool, gets a running result, and continues.
const start = Effect.gen(function* () {
  const first = yield* ai.generate(request([Message.user(prompt)]))
  const call = calls(first.message).find((part) => part.name === "get_weather")
  expect(call).toBeDefined()
  const history = [Message.user(prompt), first.message, ...running(first.message)]
  const second = yield* ai.generate(request(history))
  expect(calls(second.message)).toEqual([])
  return { call: call!, history: [...history, second.message] }
})

describe("async tools recorded: OpenAI Responses", () => {
  recorded.effect("continues past a running call and uses its late result", () =>
    Effect.gen(function* () {
      const started = yield* start
      const final = yield* ai.generate(request([...started.history, late(started.call)]))

      expect(Message.text(final.message)).toContain("22")
      expect(final.finish.reason).toBe("stop")
    }),
  )

  recorded.effect("replays a history with a running call", () =>
    Effect.gen(function* () {
      const first = yield* ai.generate(request([Message.user(prompt)]))
      const history = [Message.user(prompt), first.message, ...running(first.message)]
      const replayed = yield* Effect.forEach([1, 2], () => ai.generate(request(history)))
      const body = yield* bodyOf(request(history))

      expect(replayed.map((response) => response.finish.reason)).not.toContain("error")
      expect(body.input).toContainEqual(expect.objectContaining({ type: "function_call", async: true }))
      expect(body.input).not.toContainEqual(expect.objectContaining({ type: "function_call_output" }))
      // GPT-6 takes tool updates in place, so the tools go in a leading `additional_tools` item.
      expect(body.input.find((item: { type: string }) => item.type === "additional_tools").tools).toEqual([
        expect.objectContaining({ name: "get_weather", async: true }),
      ])
    }),
  )

  recorded.effect("switches mid-session to a model without async tools", () =>
    Effect.gen(function* () {
      const started = yield* start
      const switched = request([...started.history, late(started.call)], ordinary)
      const final = yield* ai.generate(switched)
      const body = yield* bodyOf(switched)
      const index = body.input.findIndex((item: { type: string }) => item.type === "function_call")

      expect(Message.text(final.message)).toContain("22")
      expect(JSON.stringify(body)).not.toContain('"async"')
      expect(body.input[index + 1]).toEqual({ type: "function_call_output", call_id: started.call.id, output: RESULT })
    }),
  )

  recorded.effect("awaits an async tool in ai.loop like any tool", () =>
    Effect.gen(function* () {
      const events = Array.from(
        yield* ai
          .loop({
            model,
            prompt: "What's the weather in Paris? Use the tool.",
            tools: [tool({ ...weather, output: Schema.String, execute: () => Effect.succeed(RESULT) })],
            maxTokens: 2048,
            native,
          })
          .pipe(Stream.runCollect),
      )
      const results = events.flatMap((event) => (event.type === "tool-result" ? [event] : []))
      const finish = events.at(-1)

      expect(results.length).toBeGreaterThan(0)
      expect(results.map((event) => event.result)).toEqual(results.map(() => ({ type: "text", value: RESULT })))
      expect(finish?.type === "finish" ? Message.text(finish.message!) : "").toContain("22")
    }),
  )
})
