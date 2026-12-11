import { describe, expect, test } from "bun:test"
import { toStandardJsonSchema } from "@valibot/to-json-schema"
import { Effect, Schema, Stream } from "effect"
import * as v from "valibot"
import { z } from "zod"
import { ai, StreamEvent, Message } from "../src/effect.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import { Auth } from "../src/route/auth.js"
import { compileRequest } from "../src/route/client.js"
import { Alibaba } from "../src/providers/alibaba.js"
import { AmazonBedrock } from "../src/providers/amazon-bedrock.js"
import { Anthropic } from "../src/providers/anthropic.js"
import { Google } from "../src/providers/google.js"
import { OpenAI } from "../src/providers/openai.js"
import { Venice } from "../src/providers/venice.js"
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

      const events = Array.from(
        yield* ai.loop({ model, prompt: "Pick a city.", tools: [echo], schema: City }).pipe(Stream.runCollect),
      )
      expect(events.some((event) => "name" in event && event.name === "generate_object")).toBe(false)

      yield* client.push(
        TestLLM.toolCalls(
          StreamEvent.toolCall({ id: "call-1", name: "echo", input: { value: "Paris" } }),
          StreamEvent.toolCall({ id: "call-2", name: "generate_object", input: { city: "Paris" } }),
        ),
      )

      const result = yield* ai.collect(ai.loop({ model, prompt: "Pick a city.", tools: [echo], schema: City }))

      expect(yield* client.requests()).toHaveLength(2)
      expect(result.object).toEqual({ city: "Paris" })
      expect(result.messages.map((message) => message.role)).toEqual(["assistant", "tool"])
      expect(result.messages[0].content).toEqual([
        expect.objectContaining({ type: "tool-call", id: "call-1", name: "echo" }),
        expect.objectContaining({ type: "text", text: '{"city":"Paris"}' }),
      ])
      expect(result.messages[1].content).toEqual([
        expect.objectContaining({ id: "call-1", result: { type: "text", value: "Paris" } }),
      ])
      expect(result.message).toBe(result.messages[0])
    }),
  )

  scripted.effect("stream translates hidden fallback tool deltas into text events that agree with finish.message", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.toolCalls(
          StreamEvent.toolInputStart({ id: "call-1", name: "generate_object" }),
          StreamEvent.toolInputDelta({ id: "call-1", name: "generate_object", text: '{"city":' }),
          StreamEvent.toolInputDelta({ id: "call-1", name: "generate_object", text: '"Paris"}' }),
          StreamEvent.toolInputEnd({ id: "call-1", name: "generate_object" }),
          StreamEvent.toolCall({ id: "call-1", name: "generate_object", input: { city: "Paris" } }),
        ),
      )

      const events = Array.from(
        yield* ai.stream({ model, prompt: "Pick a city.", schema: City }).pipe(Stream.runCollect),
      )

      expect(events.map((event) => event.type)).toEqual(["text-start", "text-delta", "text-delta", "text-end", "finish"])
      expect(events.filter((event) => event.type === "text-delta").map((event) => event.text)).toEqual([
        '{"city":',
        '"Paris"}',
      ])
      const finish = events.at(-1)
      expect(finish?.type === "finish" && finish.reason).toBe("stop")
      expect(finish?.type === "finish" && finish.object).toEqual({ city: "Paris" })
      expect(finish?.type === "finish" && finish.message?.content).toEqual([{ type: "text", text: '{"city":"Paris"}' }])
    }),
  )

  scripted.effect("stream turns hidden fallback tool-input-error into a StructuredOutput decode error without leaking tool events", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.toolCalls(
          StreamEvent.toolInputStart({ id: "call-1", name: "generate_object" }),
          StreamEvent.toolInputDelta({ id: "call-1", name: "generate_object", text: '{"city":' }),
          StreamEvent.toolInputError({ id: "call-1", name: "generate_object", raw: '{"city":' }),
        ),
      )

      const seen: Array<StreamEvent> = []
      const error = yield* ai
        .stream({ model, prompt: "Pick a city.", schema: City })
        .pipe(
          Stream.tap((event) => Effect.sync(() => void seen.push(event))),
          Stream.runDrain,
          Effect.flip,
        )

      expect(seen.map((event) => event.type)).toEqual(["text-start", "text-delta", "text-end"])
      expect(error.reason).toMatchObject({ _tag: "StructuredOutput", problem: "decode" })
      expect(error.partial?.text).toBe('{"city":')
    }),
  )

  scripted.effect("loop retries when the hidden fallback tool receives invalid JSON without leaking hidden tool events", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.toolCalls(
          StreamEvent.toolInputStart({ id: "call-1", name: "generate_object" }),
          StreamEvent.toolInputDelta({ id: "call-1", name: "generate_object", text: '{"city": "Par' }),
          StreamEvent.toolInputError({ id: "call-1", name: "generate_object", raw: '{"city": "Par' }),
        ),
        TestLLM.toolCall("call-2", "generate_object", { city: "Paris" }),
      )

      const events = Array.from(
        yield* ai.loop({ model, prompt: "Pick a city.", tools: [echo], schema: City }).pipe(Stream.runCollect),
      )

      const requests = yield* client.requests()
      expect(requests).toHaveLength(2)
      expect(requests[1].messages.at(-1)).toMatchObject({
        role: "tool",
        content: [
          expect.objectContaining({
            id: "call-1",
            name: "generate_object",
            result: {
              type: "error",
              value: 'Invalid tool arguments: the input is not valid JSON. Received: {"city": "Par',
            },
          }),
        ],
      })
      expect(events.some((event) => "name" in event && event.name === "generate_object")).toBe(false)
      expect(events.some((event) => event.type === "tool-input-error" || event.type === "tool-result")).toBe(false)
      const finish = events.at(-1)
      expect(finish?.type === "finish" && finish.object).toEqual({ city: "Paris" })
    }),
  )

  scripted.effect("rejects conflicting toolChoice options with InvalidRequest instead of silently overwriting", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      const nativeModel = { ...model, capabilities: { structuredOutput: true } }
      const cases = [
        ai.generate({ model, prompt: "Pick a city.", schema: City, toolChoice: "none" }),
        ai.generate({ model, prompt: "Pick a city.", schema: City, toolChoice: "auto" }),
        ai.generate({ model, prompt: "Pick a city.", schema: City, tools: [echo], toolChoice: "required" }),
        ai.generate({
          model,
          prompt: "Pick a city.",
          schema: City,
          tools: [echo],
          toolChoice: { type: "tool", name: "echo" },
        }),
        ai.stream({ model, prompt: "Pick a city.", schema: City, toolChoice: "none" }).pipe(Stream.runDrain),
        ai.loop({ model, prompt: "Pick a city.", tools: [echo], schema: City, toolChoice: "none" }).pipe(Stream.runDrain),
        ai.loop({ model, prompt: "Pick a city.", tools: [echo], schema: City, toolChoice: "auto" }).pipe(Stream.runDrain),
        ai.loop({ model, prompt: "Pick a city.", tools: [], schema: City, toolChoice: "required" }).pipe(Stream.runDrain),
        ai.generate({
          model: nativeModel,
          prompt: "Pick a city.",
          schema: City,
          tools: [echo],
          toolChoice: { type: "tool", name: "echo" },
        }),
        ai.generate({
          model: nativeModel,
          prompt: "Pick a city.",
          schema: City,
          tools: [echo],
          toolChoice: "required",
        }),
        ai.loop({
          model,
          prompt: "Pick a city.",
          tools: [echo],
          schema: City,
          // Untyped cast to verify the hidden fallback tool cannot be forced by name.
          toolChoice: { type: "tool", name: "generate_object" } as never,
        }).pipe(Stream.runDrain),
      ]

      for (const call of cases) {
        const error = yield* call.pipe(Effect.flip)
        expect(error.reason._tag).toBe("InvalidRequest")
      }
      expect(yield* client.requests()).toHaveLength(0)
    }),
  )

  scripted.effect("user tool named generate_object does not collide with the hidden fallback tool", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      const userTool = tool({
        name: "generate_object",
        description: "User-defined generate_object tool.",
        input: Schema.Struct({ query: Schema.String }),
        execute: ({ query }) => Effect.succeed(`found:${query}`),
      })
      yield* client.push(
        TestLLM.toolCall("call-1", "generate_object", { query: "france" }),
        TestLLM.toolCall("call-2", "generate_object_1", { city: "Paris" }),
      )

      const events = Array.from(
        yield* ai.loop({ model, prompt: "Pick a city.", tools: [userTool], schema: City }).pipe(Stream.runCollect),
      )

      const requests = yield* client.requests()
      expect(requests[0].tools.map((entry) => entry.name)).toEqual(["generate_object", "generate_object_1"])
      expect(events.some((event) => "name" in event && event.name === "generate_object_1")).toBe(false)
      expect(events.filter((event) => event.type === "tool-result").map((event) => event.name)).toEqual([
        "generate_object",
      ])
      const finish = events.at(-1)
      expect(finish?.type === "finish" && finish.object).toEqual({ city: "Paris" })
    }),
  )

  scripted.effect("native structured output honors toolChoice none/auto and decodes JSON text directly", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      const nativeModel = { ...model, capabilities: { structuredOutput: true } }
      yield* client.push(TestLLM.text('{"city":"Tokyo"}', "text-1"))

      const response = yield* ai.generate({
        model: nativeModel,
        prompt: "Pick a city.",
        tools: [echo],
        toolChoice: "none",
        schema: City,
      })

      const [sent] = yield* client.requests()
      expect(sent.outputSchema).toMatchObject({ type: "object", required: ["city"] })
      expect(sent.tools.map((entry) => entry.name)).toEqual(["echo"])
      expect(sent.toolChoice).toEqual({ type: "none" })
      expect(response.object).toEqual({ city: "Tokyo" })
      expect(response.message.content).toEqual([{ type: "text", text: '{"city":"Tokyo"}' }])
    }),
  )

  scripted.effect("native structured output works across loop steps and honors step-1 forced toolChoice", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      const nativeModel = { ...model, capabilities: { structuredOutput: true } }
      yield* client.push(
        TestLLM.toolCall("call-1", "echo", { value: "Paris" }),
        TestLLM.text('{"city":"Paris"}', "text-1"),
      )

      const result = yield* ai.collect(
        ai.loop({
          model: nativeModel,
          prompt: "Pick a city.",
          tools: [echo],
          toolChoice: { type: "tool", name: "echo" },
          schema: City,
        }),
      )

      const requests = yield* client.requests()
      expect(requests.map((req) => req.toolChoice)).toEqual([
        { type: "tool", name: "echo" },
        { type: "auto", disableParallelToolUse: undefined },
      ])
      expect(requests.every((req) => req.outputSchema !== undefined)).toBe(true)
      expect(result.object).toEqual({ city: "Paris" })
      expect(result.message.content).toEqual([{ type: "text", text: '{"city":"Paris"}' }])
    }),
  )

  scripted.effect("native structured output reports missing, invalid JSON, schema mismatch and Incomplete errors", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      const nativeModel = { ...model, capabilities: { structuredOutput: true } }
      const cases = [
        { response: TestLLM.complete({ reason: "length" }, StreamEvent.textDelta({ id: "t1", text: '{"ci' })), reason: { _tag: "Incomplete", finish: { reason: "length" } } },
        { response: TestLLM.complete({ reason: "content-filter", raw: "refusal" }), reason: { _tag: "Incomplete", finish: { reason: "content-filter", raw: "refusal" } } },
        { response: TestLLM.stop(), reason: { _tag: "StructuredOutput", problem: "missing" } },
        { response: TestLLM.text("not json", "t1"), reason: { _tag: "StructuredOutput", problem: "decode" } },
        { response: TestLLM.text('{"city":123}', "t1"), reason: { _tag: "StructuredOutput", problem: "decode" } },
      ] as const
      for (const item of cases) {
        yield* client.push(item.response)
        const error = yield* ai.object({ model: nativeModel, prompt: "Pick a city.", schema: City }).pipe(Effect.flip)
        expect(error.reason).toMatchObject(item.reason)
      }
    }),
  )
})

describe("native structured output protocol lowering", () => {
  const City = Schema.Struct({ city: Schema.String, country: Schema.String })
  const Weather = z.object({ city: z.string(), unit: z.enum(["C", "F"]).default("C") })
  const Open = { type: "object", properties: { name: { type: "string" } }, additionalProperties: true } as const
  const echo = tool({
    name: "echo",
    description: "Echo a value.",
    input: Schema.Struct({ value: Schema.String }),
  })

  const capture = (target: Parameters<typeof ai.request>[0]["model"], extra: Record<string, unknown>) =>
    Effect.gen(function* () {
      const bodies: Array<Record<string, unknown>> = []
      const layer = dynamicResponse((input) =>
        Effect.sync(() => {
          bodies.push(decodeJson(input.text) as Record<string, unknown>)
          return input.respond(JSON.stringify({ error: { message: "captured" } }), {
            status: 400,
            headers: { "content-type": "application/json" },
          })
        }),
      )
      yield* ai
        .generate({ model: target, prompt: "Pick a city.", ...extra } as Parameters<typeof ai.generate>[0])
        .pipe(Effect.provide(layer), Effect.exit)
      return bodies[0]
    })

  it.effect("OpenAI Responses sends text.format with strict: true for strict schemas and strict: false for optional ones", () =>
    Effect.gen(function* () {
      const target = OpenAI.openai({ apiKey: "test", baseURL: "https://api.openai.test/v1" }).model("gpt-4.1-mini")
      const strictBody = yield* capture(target, { schema: City })
      expect(strictBody?.tools).toBeUndefined()
      expect(strictBody?.text).toEqual({
        format: {
          type: "json_schema",
          name: "response",
          schema: {
            type: "object",
            properties: { city: { type: "string" }, country: { type: "string" } },
            required: ["city", "country"],
            additionalProperties: false,
          },
          strict: true,
        },
      })

      const nonStrictBody = yield* capture(target, { schema: Weather })
      expect(nonStrictBody?.text).toMatchObject({
        format: {
          type: "json_schema",
          name: "response",
          strict: false,
        },
      })
    }),
  )

  it.effect("OpenAI Chat and wrappers send response_format without clobbering it", () =>
    Effect.gen(function* () {
      const target = OpenAI.openai({ apiKey: "test", baseURL: "https://api.openai.test/v1" }).model("gpt-4o-mini", {
        api: "chat-completions",
        capabilities: { structuredOutput: true },
      })
      const body = yield* capture(target, { schema: City })
      expect(body?.tools).toBeUndefined()
      expect(body?.response_format).toEqual({
        type: "json_schema",
        json_schema: {
          name: "response",
          schema: {
            type: "object",
            properties: { city: { type: "string" }, country: { type: "string" } },
            required: ["city", "country"],
            additionalProperties: false,
          },
          strict: true,
        },
      })

      const alibabaModel = {
        ...Alibaba.alibaba({ apiKey: "test", region: "eu-central-1", workspaceID: "ws" }).model("qwen-plus"),
        capabilities: { structuredOutput: true },
      }
      const alibabaBody = yield* capture(alibabaModel, { schema: City })
      expect(alibabaBody?.response_format).toMatchObject({ type: "json_schema" })

      const veniceModel = {
        ...Venice.venice({ apiKey: "test" }).model("venice-model"),
        capabilities: { structuredOutput: true },
      }
      const veniceBody = yield* capture(veniceModel, { schema: City })
      expect(veniceBody?.response_format).toMatchObject({ type: "json_schema" })
    }),
  )

  it.effect("Anthropic sends output_config.format (including Claude 5.5) and falls back for open objects when forced tools are supported", () =>
    Effect.gen(function* () {
      const opus55 = Anthropic.anthropic({ apiKey: "test", baseURL: "https://api.anthropic.test/v1" }).model(
        "claude-opus-5-5",
      )
      const nativeBody = yield* capture(opus55, { schema: z.object({ city: z.string() }), native: { effort: "low" } })
      expect(nativeBody?.tools).toBeUndefined()
      expect(nativeBody?.output_config).toEqual({
        effort: "low",
        format: {
          type: "json_schema",
          schema: {
            type: "object",
            properties: { city: { type: "string" } },
            required: ["city"],
            additionalProperties: false,
          },
        },
      })

      // Sonnet 4.6 supports forced tools, so an open object schema falls back to the hidden tool.
      const sonnet46 = Anthropic.anthropic({ apiKey: "test", baseURL: "https://api.anthropic.test/v1" }).model(
        "claude-sonnet-4-6",
      )
      const fallbackBody = yield* capture(sonnet46, { schema: Open })
      expect(fallbackBody?.output_config).toBeUndefined()
      expect(fallbackBody?.tool_choice).toEqual({ type: "tool", name: "generate_object" })

      // Opus 5.5 rejects forced tool choice, so an open object schema fails cleanly with InvalidRequest.
      const error = yield* ai
        .generate({ model: opus55, prompt: "Pick a city.", schema: Open })
        .pipe(
          Effect.provide(dynamicResponse(() => Effect.die("should not send HTTP"))),
          Effect.flip,
        )
      expect(error.reason._tag).toBe("InvalidRequest")
    }),
  )

  it.effect("Gemini uses native responseJsonSchema without tools or on Gemini 3+, and falls back with tools on Gemini 2.5", () =>
    Effect.gen(function* () {
      const gemini25 = {
        ...Google.google({ apiKey: "test" }).model("gemini-2.5-flash"),
        capabilities: { structuredOutput: true },
      }
      const native25 = yield* capture(gemini25, { schema: City })
      expect(native25?.tools).toBeUndefined()
      expect(native25?.generationConfig).toMatchObject({
        responseMimeType: "application/json",
        responseJsonSchema: { type: "object", required: ["city", "country"] },
      })

      const withTools25 = yield* capture(gemini25, { schema: City, tools: [echo] })
      expect(withTools25?.generationConfig).toBeUndefined()
      expect(withTools25?.toolConfig).toEqual({ functionCallingConfig: { mode: "ANY" } })

      const gemini3 = {
        ...Google.google({ apiKey: "test" }).model("gemini-3-flash"),
        capabilities: { structuredOutput: true },
      }
      const withTools3 = yield* capture(gemini3, { schema: City, tools: [echo] })
      expect(withTools3?.generationConfig).toMatchObject({
        responseMimeType: "application/json",
        responseJsonSchema: { type: "object", required: ["city", "country"] },
      })
    }),
  )

  it.effect("Bedrock Converse lowers outputSchema to outputConfig.textFormat", () =>
    Effect.gen(function* () {
      const bedrock = {
        ...AmazonBedrock.amazonBedrock({ apiKey: "test", region: "us-east-1" }).model(
          "us.anthropic.claude-sonnet-4-6-v1:0",
        ),
        capabilities: { structuredOutput: true },
      }
      const body = yield* capture(bedrock, { schema: City })
      expect(body?.toolConfig).toBeUndefined()
      expect(body?.outputConfig).toEqual({
        textFormat: {
          type: "json_schema",
          structure: {
            jsonSchema: {
              name: "response",
              schema: encodeJson({
                type: "object",
                properties: { city: { type: "string" }, country: { type: "string" } },
                required: ["city", "country"],
                additionalProperties: false,
              }),
            },
          },
        },
      })
    }),
  )

  it.effect("rejects conflicting native structured output fields alongside schema", () =>
    Effect.gen(function* () {
      const noHttp = dynamicResponse(() => Effect.die("should not send HTTP"))
      const openaiResp = OpenAI.openai({ apiKey: "test" }).model("gpt-4.1-mini")
      const openaiChat = OpenAI.openai({ apiKey: "test" }).model("gpt-4o-mini", {
        api: "chat-completions",
        capabilities: { structuredOutput: true },
      })
      const anthropic = Anthropic.anthropic({ apiKey: "test" }).model("claude-sonnet-4-6")
      const gemini = {
        ...Google.google({ apiKey: "test" }).model("gemini-2.5-flash"),
        capabilities: { structuredOutput: true },
      }
      const bedrock = {
        ...AmazonBedrock.amazonBedrock({ apiKey: "test", region: "us-east-1" }).model(
          "us.anthropic.claude-sonnet-4-6-v1:0",
        ),
        capabilities: { structuredOutput: true },
      }

      const calls = [
        ai.generate({ model: openaiResp, prompt: "Hi", schema: City, native: { text: { format: { type: "text" } } } }),
        ai.generate({ model: openaiChat, prompt: "Hi", schema: City, native: { response_format: { type: "json_object" } } }),
        ai.generate({
          model: anthropic,
          prompt: "Hi",
          schema: City,
          native: { outputConfig: { format: { type: "json_schema", schema: { type: "object" } } } },
        }),
        ai.generate({ model: gemini, prompt: "Hi", schema: City, native: { responseMimeType: "application/json" } }),
        ai.generate({
          model: bedrock,
          prompt: "Hi",
          schema: City,
          native: { outputFormat: { type: "json_schema", schema: { type: "object" } } },
        }),
      ]

      for (const call of calls) {
        const error = yield* call.pipe(Effect.provide(noHttp), Effect.flip)
        expect(error.reason._tag).toBe("InvalidRequest")
      }
    }),
  )
})
