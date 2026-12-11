import { describe, expect, test } from "bun:test"
import { toStandardJsonSchema } from "@valibot/to-json-schema"
import { Effect, Schema, Stream } from "effect"
import * as v from "valibot"
import { z } from "zod"
import { ai, StreamEvent, Message } from "../src/effect.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import { Auth } from "../src/route/auth.js"
import { compileRequest } from "../src/route/client.js"
import { Anthropic } from "../src/providers/anthropic.js"
import { OpenAI } from "../src/providers/openai.js"
import { toDefinitions, tool } from "../src/tool.js"
import { TestLLM } from "../src/testing.js"
import { it, testEffect } from "./lib/effect.js"
import { dynamicResponse } from "./lib/http.js"
import { finishChunk, toolCallChunk } from "./lib/openai-chunks.js"
import { sseEvents } from "./lib/sse.js"
import { languageModel } from "./lib/model.js"

type OpenAIChatBody = {
  readonly tool_choice?: unknown
  readonly tools?: ReadonlyArray<{
    readonly function: {
      readonly parameters: unknown
    }
  }>
}

const model = languageModel({
  id: "gpt-4o-mini",
  provider: "openai",
  api: OpenAIChat.api.with({ baseURL: "https://api.openai.test/v1/", auth: Auth.bearer("test") }),
})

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
      expect(error.partial?.text).toBe('{"value":"not-a-number"}')
    }),
  )
})

describe("ai.generate with a Standard Schema", () => {
  const answering = (input: string, bodies: OpenAIChatBody[]) =>
    dynamicResponse((request) =>
      Effect.sync(() => {
        bodies.push(decodeBody(request.text))
        return request.respond(
          sseEvents(toolCallChunk("call_1", "generate_object", input), finishChunk("tool_calls")),
          {
            headers: { "content-type": "text/event-stream" },
          },
        )
      }),
    )

  it.effect("sends a Zod schema's JSON Schema and decodes the answer with it", () =>
    Effect.gen(function* () {
      const bodies: OpenAIChatBody[] = []
      const response = yield* ai
        .generate({
          model,
          prompt: "Return a structured weather report.",
          schema: z.object({ city: z.string(), unit: z.enum(["C", "F"]).default("C") }),
        })
        .pipe(Effect.provide(answering('{"city":"Paris"}', bodies)))

      expect(response.object).toEqual({ city: "Paris", unit: "C" })
      expect(bodies[0].tool_choice).toEqual({ type: "function", function: { name: "generate_object" } })
      expect(bodies[0].tools?.[0]?.function.parameters).toEqual({
        type: "object",
        properties: { city: { type: "string" }, unit: { type: "string", enum: ["C", "F"], default: "C" } },
        required: ["city"],
      })
    }),
  )

  it.effect("sends a Valibot schema's JSON Schema and decodes the answer with it", () =>
    Effect.gen(function* () {
      const bodies: OpenAIChatBody[] = []
      const response = yield* ai
        .generate({
          model,
          prompt: "Extract the user.",
          schema: toStandardJsonSchema(v.object({ name: v.string(), age: v.number() })),
        })
        .pipe(Effect.provide(answering('{"name":"Ada","age":30}', bodies)))

      expect(response.object).toEqual({ name: "Ada", age: 30 })
      expect(bodies[0].tools?.[0]?.function.parameters).toMatchObject({
        type: "object",
        properties: { name: { type: "string" }, age: { type: "number" } },
        required: ["name", "age"],
      })
    }),
  )

  it.effect("fails with a decode error when the answer does not match a Zod schema", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate({ model, prompt: "Return a structured value.", schema: z.object({ value: z.number() }) })
        .pipe(Effect.provide(answering('{"value":"not-a-number"}', [])), Effect.flip)

      expect(error.message).toContain("schema decode failed")
      expect(error.partial?.text).toBe('{"value":"not-a-number"}')
    }),
  )
})

describe("schema on ai.stream and ai.loop", () => {
  const City = Schema.Struct({ city: Schema.String })
  const scripted = testEffect(TestLLM.layer())
  const echo = tool({
    name: "echo",
    description: "Echo a value.",
    input: Schema.Struct({ value: Schema.String }),
    execute: ({ value }) => Effect.succeed(value),
  })

  scripted.effect("ai.object names why it has no answer instead of a decode error", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      const call = (input: unknown) => StreamEvent.toolCall({ id: "call-1", name: "generate_object", input })
      const cases = [
        {
          finish: { reason: "length" },
          events: [call({})],
          reason: { _tag: "Incomplete", finish: { reason: "length" } },
        },
        {
          finish: { reason: "content-filter", raw: "SAFETY" },
          events: [],
          reason: { _tag: "Incomplete", finish: { reason: "content-filter", raw: "SAFETY" } },
        },
        { finish: { reason: "stop" }, events: [], reason: { _tag: "StructuredOutput", problem: "missing" } },
        {
          finish: { reason: "tool-calls" },
          events: [call({ city: 1 })],
          reason: { _tag: "StructuredOutput", problem: "decode" },
        },
      ] as const
      for (const item of cases) {
        yield* client.push(TestLLM.complete(item.finish, ...item.events))
        const error = yield* ai.object({ model, prompt: "Pick a city.", schema: City }).pipe(Effect.flip)
        expect(error.reason).toMatchObject(item.reason)
        expect(error.isRetryable).toBe(false)
      }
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
        OpenAI.openai({ apiKey: "test" }).model("gpt-4o-mini", { api: "chat-completions" }),
        OpenAI.openai({ apiKey: "test" }).model("gpt-5"),
        Anthropic.anthropic({ apiKey: "test" }).model("claude-sonnet-4-5"),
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

  scripted.effect("ai.text and ai.object reject built requests and tools at runtime without sending", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      const built = ai.request({ model, prompt: "Say hello." })
      const withTools = ai.request({ model, prompt: "Say hello.", tools: [echo] })

      const cases = [
        // @ts-expect-error Built requests are rejected at compile time and runtime.
        ai.text(built),
        // @ts-expect-error Built requests with tools are rejected at compile time and runtime.
        ai.text(withTools),
        // @ts-expect-error Spread built requests keep `tools` and are rejected at compile time and runtime.
        ai.text({ ...built, messages: built.messages }),
        // @ts-expect-error Plain input with `tools` is rejected at compile time and runtime.
        ai.text({ model, prompt: "Say hello.", tools: [] }),
        // @ts-expect-error Plain input with `toolChoice` is rejected at compile time and runtime.
        ai.text({ model, prompt: "Say hello.", toolChoice: "auto" }),
        // @ts-expect-error Built requests with `schema` are rejected at compile time and runtime.
        ai.object({ ...built, schema: City }),
        // @ts-expect-error Built requests with tools and `schema` are rejected at compile time and runtime.
        ai.object({ ...withTools, schema: City }),
        // @ts-expect-error Plain input with `tools` is rejected at compile time and runtime.
        ai.object({ model, prompt: "Pick a city.", tools: [echo], schema: City }),
        // @ts-expect-error Plain input with `toolChoice` is rejected at compile time and runtime.
        ai.object({ model, prompt: "Pick a city.", toolChoice: "auto", schema: City }),
        ai.text({ model, messages: [Message.tools({ add: [echo] }), Message.user("Say hello.")] }),
        ai.text({ model, messages: [Message.make(Message.tools({ add: [echo] })), Message.user("Say hello.")] }),
        ai.object({ model, messages: [Message.tools({ add: [echo] }), Message.user("Pick a city.")], schema: City }),
      ]
      for (const call of cases) {
        const error = yield* call.pipe(Effect.flip)
        expect(error.reason._tag).toBe("InvalidRequest")
        expect(error.message).toContain("ai.generate")
      }
      expect(yield* client.requests()).toHaveLength(0)
    }),
  )

  scripted.effect("ai.text returns only a complete answer, even an empty one, and fails on any other stop", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      const text = (value: string) => [
        StreamEvent.textStart({ id: "text-1" }),
        StreamEvent.textDelta({ id: "text-1", text: value }),
        StreamEvent.textEnd({ id: "text-1" }),
      ]
      for (const answer of ["Hello", ""]) {
        yield* client.push(TestLLM.complete({ reason: "stop" }, ...(answer === "" ? [] : text(answer))))
        expect(yield* ai.text({ model, prompt: "Say hello." })).toBe(answer)
      }
      const finishes = [
        { reason: "length", raw: "max_tokens" },
        { reason: "content-filter", raw: "content_filter" },
        { reason: "content-filter", raw: "refusal" },
        { reason: "tool-calls", raw: "tool_calls" },
        { reason: "error", raw: "ERROR" },
        { reason: "unknown", raw: "PAUSED" },
      ] as const
      for (const finish of finishes) {
        yield* client.push(TestLLM.complete(finish, ...text("Hel")))
        const error = yield* ai.text({ model, prompt: "Say hello." }).pipe(Effect.flip)
        expect(error.reason).toMatchObject({ _tag: "Incomplete", finish })
        expect(error.partial?.text).toBe("Hel")
        expect(error.isRetryable).toBe(false)
        if (finish.raw === "refusal") expect(error.message).toBe("The model refused")
      }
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

      expect(events.filter((event) => event.type === "tool-result").map((event) => event.name)).toEqual(["echo"])
      expect(events.filter((event) => event.type === "finish").map((event) => event.object)).toEqual([
        { city: "Paris" },
      ])
      expect((yield* client.requests())[0]?.toolChoice?.type).toBe("required")
    }),
  )

  scripted.effect("loop ends with the answer of a step that also calls other tools, after running them", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.toolCalls(
          StreamEvent.toolCall({ id: "call-1", name: "echo", input: { value: "Paris" } }),
          StreamEvent.toolCall({ id: "call-2", name: "generate_object", input: { city: "Paris" } }),
        ),
      )

      const result = yield* ai.collect(ai.loop({ model, prompt: "Pick a city.", tools: [echo], schema: City }))

      expect(yield* client.requests()).toHaveLength(1)
      expect(result.object).toEqual({ city: "Paris" })
      expect(result.messages.map((message) => message.role)).toEqual(["assistant", "tool", "tool"])
      expect(Message.toolCalls(result.messages[0]).map((call) => call.id)).toEqual(["call-1", "call-2"])
      expect(result.messages.slice(1).map((message) => message.content[0])).toEqual([
        expect.objectContaining({ id: "call-1", result: { type: "text", value: "Paris" } }),
        expect.objectContaining({ id: "call-2", result: { type: "text", value: "Received." } }),
      ])
      expect(result.message).toBe(result.messages[0])
    }),
  )
})
