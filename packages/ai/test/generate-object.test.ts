import { describe, expect, test } from "bun:test"
import { Effect, Schema, Stream } from "effect"
import { ai, LLMEvent, Message } from "../src/effect.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import { Auth } from "../src/route.js"
import { compileRequest } from "../src/route/client.js"
import { Anthropic, OpenAI } from "../src/providers.js"
import { toDefinitions, tool } from "../src/tool.js"
import { TestLLM } from "../src/testing.js"
import { it, testEffect } from "./lib/effect.js"
import { dynamicResponse } from "./lib/http.js"
import { finishChunk, toolCallChunk } from "./lib/openai-chunks.js"
import { sseEvents } from "./lib/sse.js"

type OpenAIChatBody = {
  readonly tool_choice?: unknown
  readonly tools?: ReadonlyArray<{
    readonly function: {
      readonly parameters: unknown
    }
  }>
}

const model = OpenAIChat.route
  .with({ endpoint: { baseURL: "https://api.openai.test/v1/" }, auth: Auth.bearer("test") })
  .model({ id: "gpt-4o-mini" })

const Json = Schema.fromJsonString(Schema.Unknown)
const decodeJson = Schema.decodeUnknownSync(Json)
const encodeJson = Schema.encodeSync(Json)
const decodeBody = (text: string): OpenAIChatBody => decodeJson(text) as OpenAIChatBody

describe("tool (dynamic JSON Schema)", () => {
  test("forwards JSON Schema and description through toDefinitions", () => {
    const jsonSchema = {
      type: "object" as const,
      properties: { city: { type: "string" } },
      required: ["city"],
    }
    const lookup = tool({
      name: "lookup",
      description: "Look up something",
      input: jsonSchema,
      execute: () => Effect.succeed({ ok: true }),
    })
    const [definition] = toDefinitions([lookup])
    expect(definition?.name).toBe("lookup")
    expect(definition?.description).toBe("Look up something")
    expect(definition?.inputSchema).toEqual(jsonSchema)
  })

  it.effect("execute receives the raw input untouched", () =>
    Effect.gen(function* () {
      const seen: unknown[] = []
      const echo = tool({
        name: "echo",
        description: "echo",
        input: { type: "object" },
        execute: (params) =>
          Effect.sync(() => {
            seen.push(params)
            return { ok: true }
          }),
      })
      const result = yield* echo.execute({ hello: "world" })
      expect(seen).toEqual([{ hello: "world" }])
      expect(result).toEqual({ ok: true })
    }),
  )
})

describe("ai.generate with schema", () => {
  it.effect("forces a synthetic tool call and decodes the input", () =>
    Effect.gen(function* () {
      const bodies: OpenAIChatBody[] = []
      const layer = dynamicResponse((input) =>
        Effect.sync(() => {
          bodies.push(decodeBody(input.text))
          return input.respond(
            sseEvents(
              toolCallChunk("call_1", "generate_object", '{"city":"Paris","temp":22}'),
              finishChunk("tool_calls"),
            ),
            { headers: { "content-type": "text/event-stream" } },
          )
        }),
      )

      const response = yield* ai
        .generate({
          model,
          prompt: "Return a structured weather report.",
          schema: Schema.Struct({ city: Schema.String, temp: Schema.Number }),
        })
        .pipe(Effect.provide(layer))

      expect(response.object).toEqual({ city: "Paris", temp: 22 })
      // The answer tool's call becomes the answer's JSON text, so the message can go straight into the history.
      expect(response.message.content).toEqual([{ type: "text", text: '{"city":"Paris","temp":22}' }])
      expect(bodies).toHaveLength(1)
      expect(bodies[0].tool_choice).toEqual({ type: "function", function: { name: "generate_object" } })
      const tool = bodies[0].tools?.[0]
      expect(bodies[0].tools).toHaveLength(1)
      expect(tool).toMatchObject({
        type: "function",
        function: { name: "generate_object" },
      })
      const params = tool?.function.parameters as {
        readonly type?: unknown
        readonly required?: unknown
        readonly properties?: Record<string, unknown>
      }
      expect(params.type).toBe("object")
      expect(params.required).toEqual(["city", "temp"])
      expect(params.properties?.city).toMatchObject({ type: "string" })
      expect(params.properties?.temp).toBeDefined()
    }),
  )

  it.effect("accepts a raw JSON Schema and returns the input untouched", () =>
    Effect.gen(function* () {
      const bodies: OpenAIChatBody[] = []
      const layer = dynamicResponse((input) =>
        Effect.sync(() => {
          bodies.push(decodeBody(input.text))
          return input.respond(
            sseEvents(toolCallChunk("call_1", "generate_object", '{"name":"Ada","age":30}'), finishChunk("tool_calls")),
            { headers: { "content-type": "text/event-stream" } },
          )
        }),
      )

      const response = yield* ai
        .generate({
          model,
          prompt: "Extract the user.",
          schema: {
            type: "object",
            properties: { name: { type: "string" }, age: { type: "number" } },
            required: ["name", "age"],
          },
        })
        .pipe(Effect.provide(layer))

      expect(response.object).toEqual({ name: "Ada", age: 30 })
      expect(bodies[0].tools?.[0]?.function.parameters).toEqual({
        type: "object",
        properties: { name: { type: "string" }, age: { type: "number" } },
        required: ["name", "age"],
      })
    }),
  )

  it.effect("fails when the model does not call the synthetic tool", () =>
    Effect.gen(function* () {
      const layer = dynamicResponse((input) =>
        Effect.sync(() =>
          input.respond(sseEvents({ id: "x", choices: [{ delta: { content: "no thanks" }, finish_reason: "stop" }] }), {
            headers: { "content-type": "text/event-stream" },
          }),
        ),
      )

      const exit = yield* ai
        .generate({
          model,
          prompt: "Return a structured value.",
          schema: Schema.Struct({ value: Schema.Number }),
        })
        .pipe(Effect.provide(layer), Effect.exit)

      expect(exit._tag).toBe("Failure")
    }),
  )

  it.effect("fails with a decode error when the tool input does not match the schema", () =>
    Effect.gen(function* () {
      const layer = dynamicResponse((input) =>
        Effect.sync(() =>
          input.respond(
            sseEvents(
              toolCallChunk("call_1", "generate_object", '{"value":"not-a-number"}'),
              finishChunk("tool_calls"),
            ),
            { headers: { "content-type": "text/event-stream" } },
          ),
        ),
      )

      const error = yield* ai
        .generate({
          model,
          prompt: "Return a structured value.",
          schema: Schema.Struct({ value: Schema.Number }),
        })
        .pipe(Effect.provide(layer), Effect.flip)

      expect(error.message).toContain("schema decode failed")
      expect(error.partial && Message.toolCalls(error.partial.message)[0]?.input).toEqual({ value: "not-a-number" })
    }),
  )
})

describe("schema on ai.stream and ai.loop", () => {
  const City = Schema.Struct({ city: Schema.String })
  const scripted = testEffect(TestLLM.testLayer())
  const notRun = "Not run: the final answer was already given."
  const notRunMessage = (id: string) => Message.tool({ id, name: "echo", result: { type: "error", value: notRun } })
  // Every client tool call in the compiled body has a result, for each wire format.
  const expectReplayable = (messages: ReadonlyArray<Message>) =>
    Effect.gen(function* () {
      const bodies = {
        chat: yield* compileRequest(
          ai.request({ model: OpenAI.configure({ apiKey: "test" }).chat("gpt-4o-mini"), messages }),
        ),
        responses: yield* compileRequest(
          ai.request({ model: OpenAI.configure({ apiKey: "test" }).responses("gpt-5"), messages }),
        ),
        anthropic: yield* compileRequest(
          ai.request({ model: Anthropic.configure({ apiKey: "test" }).model("claude-sonnet-4-5"), messages }),
        ),
      }
      const pairs = (body: unknown): { calls: string[]; results: string[] } => {
        const calls: string[] = []
        const results: string[] = []
        const visit = (value: unknown): void => {
          if (Array.isArray(value)) return value.forEach(visit)
          if (typeof value !== "object" || value === null) return
          const record = value as Record<string, unknown>
          if (record.type === "tool_use" || record.type === "function_call")
            calls.push(String(record.call_id ?? record.id))
          if (record.type === "function" && typeof record.id === "string") calls.push(record.id)
          if (record.type === "tool_result") results.push(String(record.tool_use_id))
          if (record.type === "function_call_output" || record.role === "tool")
            results.push(String(record.call_id ?? record.tool_call_id))
          Object.values(record).forEach(visit)
        }
        visit(body)
        return { calls, results }
      }
      for (const [name, compiled] of Object.entries(bodies)) {
        const found = pairs(compiled.body)
        expect(found.calls.length).toBeGreaterThan(0)
        expect({ name, calls: found.calls.toSorted() }).toEqual({ name, calls: found.results.toSorted() })
        expect(encodeJson(compiled.body)).toContain(notRun)
        expect(encodeJson(compiled.body)).not.toContain("generate_object")
      }
    })
  const echo = tool({
    name: "echo",
    description: "Echo a value.",
    input: Schema.Struct({ value: Schema.String }),
    execute: ({ value }) => Effect.succeed(value),
  })

  scripted.effect("reports the token limit instead of a decode error when output is cut off", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.complete({ reason: "length" }, LLMEvent.toolCall({ id: "call-1", name: "generate_object", input: {} })),
      )

      const error = yield* ai.generate({ model, prompt: "Pick a city.", schema: City, maxTokens: 1 }).pipe(Effect.flip)

      expect(error.message).toContain("output hit the token limit")
      expect(error.message).not.toContain("schema decode failed")
      expect(error.partial && Message.toolCalls(error.partial.message)[0]?.name).toBe("generate_object")
    }),
  )

  scripted.effect("stream puts the decoded object on finish", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.toolCall("call-1", "generate_object", { city: "Paris" }))

      const events = Array.from(
        yield* ai.stream({ model, prompt: "Pick a city.", schema: City }).pipe(Stream.runCollect),
      )

      const finish = events.at(-1)
      expect(finish?.type === "finish" && finish.object).toEqual({ city: "Paris" })
      expect(finish?.type === "finish" && finish.message?.content).toEqual([{ type: "text", text: '{"city":"Paris"}' }])
    }),
  )

  scripted.effect("collect keeps the answer tool's call out of the history", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.toolCall("call-1", "generate_object", { city: "Paris" }))

      const result = yield* ai.collect(ai.stream({ model, prompt: "Pick a city.", schema: City }))

      expect(result.object).toEqual({ city: "Paris" })
      expect(result.messages).toEqual([result.message])
      expect(result.message.content).toEqual([{ type: "text", text: '{"city":"Paris"}' }])
      expect(result.steps[0]?.message).toBe(result.message)
    }),
  )

  scripted.effect("the hidden tool and native JSON text leave the same history", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.toolCall("call-1", "generate_object", { city: "Paris" }))
      yield* client.push(TestLLM.text('{"city":"Paris"}', "text-1"))

      const hidden = yield* ai.generate({ model, prompt: "Pick a city.", schema: City })
      const native = yield* ai.generate({ model, prompt: "Pick a city. Answer in JSON." })

      expect(hidden.object).toEqual({ city: "Paris" })
      expect(native.message.content).toEqual([{ type: "text", text: '{"city":"Paris"}' }])
      expect(hidden.message.content).toEqual(native.message.content)
    }),
  )

  scripted.effect("a follow-up request replays the answer as text, with no tool call", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.toolCall("call-1", "generate_object", { city: "Paris" }))
      const answer = yield* ai.generate({ model, prompt: "Pick a city.", schema: City })
      const messages = [Message.user("Pick a city."), answer.message, Message.user("Why that one?")]

      for (const target of [
        OpenAI.configure({ apiKey: "test" }).chat("gpt-4o-mini"),
        OpenAI.configure({ apiKey: "test" }).responses("gpt-5"),
        Anthropic.configure({ apiKey: "test" }).model("claude-sonnet-4-5"),
      ]) {
        const body = encodeJson((yield* compileRequest(ai.request({ model: target, messages }))).body)
        expect(body).not.toContain("generate_object")
        expect(body).toContain(encodeJson('{"city":"Paris"}').slice(1, -1))
      }
    }),
  )

  scripted.effect("ai.text and ai.object return the answer alone", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.text("Hello.", "text-1"))
      yield* client.push(TestLLM.toolCall("call-1", "generate_object", { city: "Paris" }))

      expect(yield* ai.text({ model, prompt: "Say hello." })).toBe("Hello.")
      expect(yield* ai.object({ model, prompt: "Pick a city.", schema: City })).toEqual({ city: "Paris" })
    }),
  )

  scripted.effect("loop runs tools, leaves the answer tool alone and decodes it on the loop's one finish", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.toolCall("call-1", "echo", { value: "Paris" }))
      yield* client.push(TestLLM.toolCall("call-2", "generate_object", { city: "Paris" }))

      const events = Array.from(
        yield* ai.loop({ model, prompt: "Pick a city.", tools: [echo], schema: City }).pipe(Stream.runCollect),
      )

      expect(events.filter(LLMEvent.is.toolResult).map((event) => event.name)).toEqual(["echo"])
      expect(events.filter((event) => event.type === "finish").map((event) => event.object)).toEqual([
        { city: "Paris" },
      ])
      expect((yield* client.requests())[0]?.toolChoice?.type).toBe("required")
    }),
  )

  scripted.effect("loop ends at a step that calls the answer tool alongside another tool", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.toolCalls(
          LLMEvent.toolCall({ id: "call-1", name: "echo", input: { value: "Paris" } }),
          LLMEvent.toolCall({ id: "call-2", name: "generate_object", input: { city: "Paris" } }),
        ),
      )

      const events = Array.from(
        yield* ai.loop({ model, prompt: "Pick a city.", tools: [echo], schema: City }).pipe(Stream.runCollect),
      )

      expect(events.filter(LLMEvent.is.toolResult)).toEqual([
        expect.objectContaining({ id: "call-1", result: { type: "error", value: notRun } }),
      ])
      expect(events.at(-2)?.type).toBe("tool-result")
      expect(events.filter((event) => event.type === "finish").map((event) => event.object)).toEqual([
        { city: "Paris" },
      ])
      expect(yield* client.requests()).toHaveLength(1)
    }),
  )

  scripted.effect("answers calls left beside the answer with an error, so the loop's history replays", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.toolCall("call-1", "echo", { value: "Lyon" }))
      yield* client.push(
        TestLLM.toolCalls(
          LLMEvent.toolCall({ id: "call-2", name: "echo", input: { value: "Paris" } }),
          LLMEvent.toolCall({ id: "call-3", name: "generate_object", input: { city: "Paris" } }),
          LLMEvent.toolCall({ id: "call-4", name: "echo", input: { value: "Rome" } }),
        ),
      )

      const result = yield* ai.collect(ai.loop({ model, prompt: "Pick a city.", tools: [echo], schema: City }))

      expect(result.object).toEqual({ city: "Paris" })
      expect(result.message.content).toEqual([
        expect.objectContaining({ type: "tool-call", id: "call-2" }),
        { type: "text", text: '{"city":"Paris"}' },
        expect.objectContaining({ type: "tool-call", id: "call-4" }),
      ])
      expect(result.steps.at(-1)?.message).toBe(result.message)
      expect(result.messages.slice(-3)).toEqual([result.message, notRunMessage("call-2"), notRunMessage("call-4")])
      yield* expectReplayable([Message.user("Pick a city."), ...result.messages, Message.user("Why that one?")])
    }),
  )

  scripted.effect("stream and generate answer calls left beside the answer the same way", () =>
    Effect.gen(function* () {
      const step = TestLLM.toolCalls(
        LLMEvent.toolCall({ id: "call-1", name: "echo", input: { value: "Paris" } }),
        LLMEvent.toolCall({ id: "call-2", name: "generate_object", input: { city: "Paris" } }),
      )
      const client = yield* TestLLM.Test
      yield* client.push(step, step)
      const input = { model, prompt: "Pick a city.", tools: [echo], schema: City }

      const collected = yield* ai.collect(ai.stream(input))
      const generated = yield* ai.generate(input)

      for (const result of [collected, generated]) {
        expect(result.object).toEqual({ city: "Paris" })
        expect(result.messages).toEqual([result.message, notRunMessage("call-1")])
        yield* expectReplayable([Message.user("Pick a city."), ...result.messages])
      }
      expect(collected.steps).toHaveLength(1)
    }),
  )

  scripted.effect("keeps provider-executed calls beside the answer, with their results", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.toolCalls(
          LLMEvent.toolCall({ id: "call-1", name: "web_search", input: {}, providerExecuted: true }),
          LLMEvent.toolResult({ id: "call-1", name: "web_search", result: { type: "json", value: [] } }),
          LLMEvent.toolCall({ id: "call-2", name: "generate_object", input: { city: "Paris" } }),
        ),
      )

      const result = yield* ai.collect(ai.loop({ model, prompt: "Pick a city.", tools: [echo], schema: City }))

      expect(result.message.content).toEqual([
        expect.objectContaining({ type: "tool-call", id: "call-1", providerExecuted: true }),
        expect.objectContaining({ type: "tool-result", id: "call-1" }),
        { type: "text", text: '{"city":"Paris"}' },
      ])
      expect(result.messages).toEqual([result.message])
    }),
  )
})
