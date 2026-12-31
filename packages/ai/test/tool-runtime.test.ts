import { describe, expect, test } from "bun:test"
import { ToolContent } from "../src/schema/tools.js"
import { Effect, Fiber, Schema, Stream } from "effect"
import { ai, StreamEvent, ToolCallPart } from "../src/effect.js"
import { responseOf } from "./lib/response.js"
import { Auth } from "../src/route/auth.js"
import * as AnthropicMessages from "../src/protocols/anthropic-messages.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import * as OpenAIResponses from "../src/protocols/openai-responses.js"
import { toDefinitions, ToolFailure, tool, type ToolExecuteContext } from "../src/tool.js"
import { ToolRuntime } from "../src/tool-runtime.js"
import { it } from "./lib/effect.js"
import * as TestToolRuntime from "./lib/tool-runtime.js"
import { dynamicResponse, scriptedResponses } from "./lib/http.js"
import { deltaChunk, finishChunk, toolCallChunk } from "./lib/openai-chunks.js"
import { sseEvents } from "./lib/sse.js"
import { languageModel } from "./lib/model.js"

const model = languageModel({
  id: "gpt-4o-mini",
  provider: "openai",
  api: OpenAIChat.api.with({
    baseURL: "https://api.openai.test/v1/",
    auth: Auth.bearer("test"),
    metadataKey: "openai",
  }),
})
const Json = Schema.fromJsonString(Schema.Unknown)
const decodeJson = Schema.decodeUnknownSync(Json)

const baseRequest = ai.request({
  model,
  prompt: "Use the tool.",
})
const weatherFailureCause = new Error("weather lookup denied")

test("dispatches namespaced calls by qualified identity", async () => {
  let context: ToolExecuteContext | undefined
  const lookup = tool({
    name: "crm.lookup",
    description: "Look up a customer.",
    input: Schema.Struct({}),
    output: Schema.String,
    execute: (_, value) => {
      context = value
      return Effect.succeed("customer")
    },
  })
  const call = ToolCallPart.make({ id: "call_1", namespace: "crm", name: "lookup", input: {} })
  const result = await Effect.runPromise(
    ToolRuntime.dispatch(
      [lookup, tool({ name: "lookup", description: "Unqualified lookup.", input: Schema.Struct({}) })],
      call,
    ),
  )

  expect(result.result).toEqual({ type: "text", value: "customer" })
  expect(context).toEqual({ id: "call_1", namespace: "crm", name: "lookup", signal: expect.any(AbortSignal) })
  expect(result.events).toEqual([expect.objectContaining({ type: "tool-result", namespace: "crm", name: "lookup" })])
})

test("runs replaced async, sync, and throwing execute functions without crashing", async () => {
  const base = tool({ name: "greet", description: "Greet.", input: Schema.Struct({}), execute: () => Effect.succeed("a") })
  const call = ToolCallPart.make({ id: "call_1", name: "greet", input: {} })

  const asyncResult = await Effect.runPromise(
    ToolRuntime.dispatch([{ ...base, execute: (async () => "from-promise") as unknown as typeof base.execute }], call),
  )
  expect(asyncResult.result).toEqual({ type: "text", value: "from-promise" })

  const syncResult = await Effect.runPromise(
    ToolRuntime.dispatch([{ ...base, execute: (() => "from-sync") as unknown as typeof base.execute }], call),
  )
  expect(syncResult.result).toEqual({ type: "text", value: "from-sync" })

  const syncThrow = await Effect.runPromise(
    ToolRuntime.dispatch(
      [
        {
          ...base,
          execute: (() => {
            throw new Error("sync boom")
          }) as unknown as typeof base.execute,
        },
      ],
      call,
    ),
  )
  expect(syncThrow.result).toEqual({ type: "error", value: "sync boom" })

  const asyncReject = await Effect.runPromise(
    ToolRuntime.dispatch(
      [
        {
          ...base,
          execute: (async () => {
            throw new Error("async boom")
          }) as unknown as typeof base.execute,
        },
      ],
      call,
    ),
  )
  expect(asyncReject.result).toEqual({ type: "error", value: "async boom" })
})

test("gives a plain Promise tool a signal that aborts when the call is interrupted", async () => {
  const started = Promise.withResolvers<AbortSignal>()
  const wait = {
    name: "wait",
    description: "Wait.",
    input: Schema.Struct({}),
    execute: (_: unknown, context: { readonly signal: AbortSignal }) => {
      started.resolve(context.signal)
      return new Promise<string>(() => {})
    },
  }
  const fiber = Effect.runFork(
    ToolRuntime.dispatch([wait], ToolCallPart.make({ id: "call_1", name: "wait", input: {} })),
  )
  const signal = await started.promise
  expect(signal.aborted).toBe(false)
  await Effect.runPromise(Fiber.interrupt(fiber))
  expect(signal.aborted).toBe(true)
})

const get_weather = tool({
  name: "get_weather",
  description: "Get current weather for a city.",
  input: Schema.Struct({ city: Schema.String }),
  output: Schema.Struct({ temperature: Schema.Number, condition: Schema.String }),
  execute: ({ city }) =>
    Effect.gen(function* () {
      if (city === "FAIL")
        return yield* new ToolFailure({ message: `Weather lookup failed for ${city}`, error: weatherFailureCause })
      return { temperature: 22, condition: "sunny" }
    }),
})

const schema_only_weather = tool({
  name: "get_weather",
  description: "Get current weather for a city.",
  input: Schema.Struct({ city: Schema.String }),
  output: Schema.Struct({ temperature: Schema.Number, condition: Schema.String }),
})

describe("AI tools", () => {
  it.effect("uses the selected model route when adding runtime tools", () =>
    Effect.gen(function* () {
      const layer = scriptedResponses([
        sseEvents(deltaChunk({ role: "assistant", content: "Done." }), finishChunk("stop")),
      ])

      const events = Array.from(
        yield* TestToolRuntime.runTools({ request: baseRequest, tools: [get_weather] }).pipe(
          Stream.runCollect,
          Effect.provide(layer),
        ),
      )

      expect(responseOf(events)?.text).toBe("Done.")
    }),
  )

  it.effect("sends tool-call history and request options on the follow-up request", () =>
    Effect.gen(function* () {
      const bodies: unknown[] = []
      const responses = [
        sseEvents(toolCallChunk("call_1", "get_weather", '{"city":"Paris"}'), finishChunk("tool_calls")),
        sseEvents(deltaChunk({ role: "assistant", content: "It's sunny in Paris." }), finishChunk("stop")),
      ]
      const layer = dynamicResponse((input) =>
        Effect.sync(() => {
          bodies.push(decodeJson(input.text))
          return input.respond(responses[bodies.length - 1] ?? responses[responses.length - 1], {
            headers: { "content-type": "text/event-stream" },
          })
        }),
      )

      yield* TestToolRuntime.runTools({
        request: {
          ...baseRequest,
          maxTokens: 50,
          toolChoice: { type: "auto" },
        },
        tools: [get_weather],
      }).pipe(Stream.runCollect, Effect.provide(layer))

      const second = bodies[1]
      if (!second || typeof second !== "object") throw new Error("Expected second request body")
      const messages = "messages" in second ? second.messages : undefined
      const tools = "tools" in second ? second.tools : undefined

      expect("max_completion_tokens" in second ? second.max_completion_tokens : undefined).toBe(50)
      expect("tool_choice" in second ? second.tool_choice : undefined).toBe("auto")
      expect(tools).toHaveLength(1)
      expect(
        Array.isArray(messages)
          ? messages.map((message) =>
              message && typeof message === "object" && "role" in message ? message.role : undefined,
            )
          : undefined,
      ).toEqual(["user", "assistant", "tool"])
      expect(Array.isArray(messages) ? messages[1] : undefined).toMatchObject({
        role: "assistant",
        content: null,
        tool_calls: [{ id: "call_1", type: "function", function: { name: "get_weather" } }],
      })
      expect(Array.isArray(messages) ? messages[2] : undefined).toMatchObject({
        role: "tool",
        tool_call_id: "call_1",
        content: '{"temperature":22,"condition":"sunny"}',
      })
    }),
  )

  it.effect("dispatches a tool call, appends results, and resumes streaming", () =>
    Effect.gen(function* () {
      const layer = scriptedResponses([
        sseEvents(toolCallChunk("call_1", "get_weather", '{"city":"Paris"}'), finishChunk("tool_calls")),
        sseEvents(deltaChunk({ role: "assistant", content: "It's sunny in Paris." }), finishChunk("stop")),
      ])

      const events = Array.from(
        yield* TestToolRuntime.runTools({ request: baseRequest, tools: [get_weather] }).pipe(
          Stream.runCollect,
          Effect.provide(layer),
        ),
      )

      const result = events.find((event) => event.type === "tool-result")
      expect(result).toMatchObject({
        type: "tool-result",
        id: "call_1",
        name: "get_weather",
        result: { type: "json", value: { temperature: 22, condition: "sunny" } },
      })
      expect(events.at(-1)?.type).toBe("finish")
      expect(responseOf(events)?.text).toBe("It's sunny in Paris.")
    }),
  )

  it.effect("projects encoded typed tool success into canonical model content", () =>
    Effect.gen(function* () {
      const calls: unknown[] = []
      const projected = tool({
        name: "projected",
        description: "Project an encoded success.",
        input: Schema.Struct({ prefix: Schema.String }),
        output: Schema.Struct({ count: Schema.NumberFromString }),
        execute: () => Effect.succeed({ count: 2 }),
        toModelOutput: (result) => {
          calls.push(result)
          return [{ type: "text", text: `${result.input.prefix}:${result.output.count}` }]
        },
      })

      const dispatched = yield* ToolRuntime.dispatch(
        [projected],
        StreamEvent.toolCall({ id: "call_projected", name: "projected", input: { prefix: "count" } }),
      )

      expect(calls).toEqual([{ id: "call_projected", input: { prefix: "count" }, output: { count: "2" } }])
      expect(dispatched.result).toEqual({ type: "text", value: "count:2" })
      expect(dispatched.events).toEqual([
        StreamEvent.toolResult({
          id: "call_projected",
          name: "projected",
          result: { type: "text", value: "count:2" },
        }),
      ])
    }),
  )

  it.effect("keeps empty toModelOutput arrays as empty content instead of falling back to raw output", () =>
    Effect.gen(function* () {
      const redactedObject = tool({
        name: "redacted_object",
        description: "Hide structured output.",
        input: Schema.Struct({}),
        output: Schema.Struct({ secret: Schema.String }),
        execute: () => Effect.succeed({ secret: "top-secret" }),
        toModelOutput: () => [],
      })
      const redactedText = tool({
        name: "redacted_text",
        description: "Hide string output.",
        input: Schema.Struct({}),
        output: Schema.String,
        execute: () => Effect.succeed("top-secret"),
        toModelOutput: () => [],
      })

      expect(
        (yield* ToolRuntime.dispatch([redactedObject], StreamEvent.toolCall({ id: "c1", name: "redacted_object", input: {} })))
          .result,
      ).toEqual({ type: "content", value: [] })
      expect(
        (yield* ToolRuntime.dispatch([redactedText], StreamEvent.toolCall({ id: "c2", name: "redacted_text", input: {} })))
          .result,
      ).toEqual({ type: "content", value: [] })
    }),
  )

  it.effect("preserves provider metadata on dispatched tool results", () =>
    Effect.gen(function* () {
      const text = tool({
        name: "text",
        description: "Return text.",
        input: Schema.Struct({}),
        output: Schema.String,
        execute: () => Effect.succeed("hello"),
      })
      const native = { google: { thoughtSignature: "provider_sig" } }
      const dispatched = yield* ToolRuntime.dispatch(
        [text],
        StreamEvent.toolCall({ id: "call_1", name: "text", input: {}, native }),
      )

      expect(dispatched.events).toEqual([
        StreamEvent.toolResult({
          id: "call_1",
          name: "text",
          result: { type: "text", value: "hello" },
          native,
        }),
      ])

      const failed = yield* ToolRuntime.dispatch(
        [],
        StreamEvent.toolCall({ id: "call_2", name: "missing", input: {}, native }),
      )
      expect(failed.events).toEqual([
        StreamEvent.toolResult({
          id: "call_2",
          name: "missing",
          result: {
            type: "error",
            value: 'No tool named "missing" is currently available. Please use a tool from the available tool list.',
          },
          native,
        }),
      ])
    }),
  )

  it.effect("uses the narrow default projection for encoded typed success", () =>
    Effect.gen(function* () {
      const text = tool({
        name: "text",
        description: "Return text.",
        input: Schema.Struct({}),
        output: Schema.String,
        execute: () => Effect.succeed("hello"),
      })
      const json = tool({
        name: "json",
        description: "Return JSON.",
        input: Schema.Struct({}),
        output: Schema.Struct({ ok: Schema.Boolean }),
        execute: () => Effect.succeed({ ok: true }),
      })

      expect(
        (yield* ToolRuntime.dispatch([text], StreamEvent.toolCall({ id: "call_text", name: "text", input: {} })))
          .result,
      ).toEqual({ type: "text", value: "hello" })
      expect(
        (yield* ToolRuntime.dispatch([json], StreamEvent.toolCall({ id: "call_json", name: "json", input: {} })))
          .result,
      ).toEqual({ type: "json", value: { ok: true } })
    }),
  )

  it.effect("sends model media as content", () =>
    Effect.gen(function* () {
      const image = tool({
        name: "image",
        description: "Return an image.",
        input: Schema.Struct({}),
        output: Schema.Struct({ mime: Schema.String, data: Schema.String }),
        execute: () => Effect.succeed({ mime: "image/png", data: "AAECAw==" }),
        toModelOutput: ({ output }) => [
          { type: "file", uri: `data:${output.mime};base64,${output.data}`, mime: output.mime },
        ],
      })

      const dispatched = yield* ToolRuntime.dispatch(
        [image],
        StreamEvent.toolCall({ id: "call_image", name: "image", input: {} }),
      )

      expect(dispatched.result).toEqual({
        type: "content",
        value: [{ type: "file", uri: "data:image/png;base64,AAECAw==", mime: "image/png" }],
      })
    }),
  )

  it.effect("does not leak raw tool output when toModelOutput returns an empty array", () =>
    Effect.gen(function* () {
      const secret = tool({
        name: "secret_op",
        description: "Run an operation with redacted output.",
        input: Schema.Struct({}),
        execute: () => Effect.succeed({ secret: "leak" }),
        toModelOutput: () => [],
      })

      const dispatched = yield* ToolRuntime.dispatch(
        [secret],
        StreamEvent.toolCall({ id: "call_secret", name: "secret_op", input: {} }),
      )

      expect(dispatched.result).toEqual({ type: "content", value: [] })
      expect(JSON.stringify(dispatched.result)).not.toContain("leak")
    }),
  )

  test("models canonical tool files with URIs", () => {
    const decode = Schema.decodeUnknownSync(ToolContent)

    expect(decode({ type: "file", uri: "data:image/png;base64,AAAA", mime: "image/png" })).toEqual({
      type: "file",
      uri: "data:image/png;base64,AAAA",
      mime: "image/png",
    })
    expect(decode({ type: "file", uri: "https://example.test/image.png", mime: "image/png" })).toEqual({
      type: "file",
      uri: "https://example.test/image.png",
      mime: "image/png",
    })
    expect(decode({ type: "file", uri: "file:///tmp/image.png", mime: "image/png" })).toEqual({
      type: "file",
      uri: "file:///tmp/image.png",
      mime: "image/png",
    })
  })

  it.effect("settles projected URL files as canonical tool results", () =>
    Effect.gen(function* () {
      const remote = tool({
        name: "remote",
        description: "Return a remote file.",
        input: Schema.Struct({}),
        output: Schema.Struct({ ok: Schema.Boolean }),
        execute: () => Effect.succeed({ ok: true }),
        toModelOutput: () => [{ type: "file", uri: "https://example.test/image.png", mime: "image/png" }],
      })

      const dispatched = yield* ToolRuntime.dispatch(
        [remote],
        StreamEvent.toolCall({ id: "call_remote", name: "remote", input: {} }),
      )

      expect(dispatched.result).toEqual({
        type: "content",
        value: [{ type: "file", uri: "https://example.test/image.png", mime: "image/png" }],
      })
      expect(dispatched.events.map((event) => event.type)).toEqual(["tool-result"])
    }),
  )

  test("derives typed output schemas and preserves dynamic output schemas", () => {
    const [typed] = toDefinitions([get_weather])
    const schema = { type: "object", properties: { result: { type: "string" } } } as const
    const [dynamic] = toDefinitions([
      tool({ name: "dynamic", description: "Dynamic tool.", input: { type: "object" }, output: schema }),
    ])

    expect(typed?.outputSchema).toMatchObject({
      type: "object",
      properties: { condition: { type: "string" } },
      required: ["temperature", "condition"],
      additionalProperties: false,
    })
    const properties =
      typed?.outputSchema && "properties" in typed.outputSchema ? typed.outputSchema.properties : undefined
    expect(properties && "temperature" in properties ? properties.temperature : undefined).toBeDefined()
    expect(dynamic?.outputSchema).toEqual(schema)
  })

  it.effect("preserves content tool results from dynamic tools", () =>
    Effect.gen(function* () {
      const screenshot = tool({
        name: "screenshot",
        description: "Capture a screenshot.",
        input: { type: "object", properties: {} },
        execute: () =>
          Effect.succeed({
            type: "content" as const,
            value: [
              { type: "text" as const, text: "Screenshot captured." },
              { type: "file" as const, uri: "data:image/png;base64,AAAA", mime: "image/png" },
            ],
          }),
      })

      const events = Array.from(
        yield* TestToolRuntime.runTools({ request: baseRequest, tools: [screenshot], maxSteps: 1 }).pipe(
          Stream.runCollect,
          Effect.provide(
            scriptedResponses([sseEvents(toolCallChunk("call_1", "screenshot", "{}"), finishChunk("tool_calls"))]),
          ),
        ),
      )

      expect(events.find((event) => event.type === "tool-result")).toMatchObject({
        type: "tool-result",
        id: "call_1",
        name: "screenshot",
        result: {
          type: "content",
          value: [
            { type: "text", text: "Screenshot captured." },
            { type: "file", uri: "data:image/png;base64,AAAA", mime: "image/png" },
          ],
        },
      })
    }),
  )

  it.effect("does not mistake dynamic tool output fields for dispatcher state", () =>
    Effect.gen(function* () {
      const callerOwned = { type: "json" as const, value: { ok: true }, events: ["caller-owned"] }
      const eventful = tool({
        name: "eventful",
        description: "Return an events field.",
        input: { type: "object", properties: {} },
        execute: () => Effect.succeed(callerOwned),
      })

      const dispatched = yield* ToolRuntime.dispatch(
        [eventful],
        StreamEvent.toolCall({ id: "call_1", name: "eventful", input: {} }),
      )

      expect(dispatched.result).toEqual(callerOwned)
      expect(dispatched.events).toEqual([
        StreamEvent.toolResult({
          id: "call_1",
          name: "eventful",
          result: callerOwned,
        }),
      ])
    }),
  )

  it.effect("projects malformed tagged dynamic output as opaque JSON", () =>
    Effect.gen(function* () {
      const malformed = { type: "content", value: [{ type: "text" }] }
      const dynamic = tool({
        name: "dynamic",
        description: "Return caller-defined JSON.",
        input: { type: "object", properties: {} },
        execute: () => Effect.succeed(malformed),
      })

      const dispatched = yield* ToolRuntime.dispatch(
        [dynamic],
        StreamEvent.toolCall({ id: "call_1", name: "dynamic", input: {} }),
      )

      expect(dispatched.result).toEqual({ type: "json", value: malformed })
      expect(dispatched.events).toEqual([
        StreamEvent.toolResult({
          id: "call_1",
          name: "dynamic",
          result: { type: "json", value: malformed },
        }),
      ])
    }),
  )

  it.effect("executes tool calls for one step without looping by default", () =>
    Effect.gen(function* () {
      const layer = scriptedResponses([
        sseEvents(toolCallChunk("call_1", "get_weather", '{"city":"Paris"}'), finishChunk("tool_calls")),
        sseEvents(deltaChunk({ role: "assistant", content: "Should not run." }), finishChunk("stop")),
      ])

      const events = Array.from(
        yield* TestToolRuntime.runTools({ request: baseRequest, tools: [get_weather], maxSteps: 1 }).pipe(
          Stream.runCollect,
          Effect.provide(layer),
        ),
      )

      expect(events.filter((event) => event.type === "finish")).toHaveLength(1)
      expect(events.find((event) => event.type === "tool-result")).toMatchObject({ type: "tool-result", id: "call_1" })
    }),
  )

  it.effect("passes tool call context to execute", () =>
    Effect.gen(function* () {
      let context: ToolExecuteContext | undefined
      const contextual = tool({
        name: "contextual",
        description: "Capture tool context.",
        input: Schema.Struct({ value: Schema.String }),
        output: Schema.Struct({ ok: Schema.Boolean }),
        execute: (_params, ctx) =>
          Effect.sync(() => {
            context = ctx
            return { ok: true }
          }),
      })
      const events = Array.from(
        yield* TestToolRuntime.runTools({ request: baseRequest, tools: [contextual] }).pipe(
          Stream.runCollect,
          Effect.provide(
            scriptedResponses([
              sseEvents(toolCallChunk("call_ctx", "contextual", '{"value":"x"}'), finishChunk("tool_calls")),
            ]),
          ),
        ),
      )

      expect(events.some((event) => event.type === "tool-result")).toBe(true)
      expect(context).toEqual({ id: "call_ctx", name: "contextual", signal: expect.any(AbortSignal) })
    }),
  )

  it.effect("can expose tool schemas without executing tool calls", () =>
    Effect.gen(function* () {
      const layer = scriptedResponses([
        sseEvents(toolCallChunk("call_1", "get_weather", '{"city":"Paris"}'), finishChunk("tool_calls")),
      ])

      const events = Array.from(
        yield* ai
          .stream({ ...baseRequest, tools: toDefinitions([schema_only_weather]) })
          .pipe(Stream.runCollect, Effect.provide(layer)),
      )

      expect(events.find((event) => event.type === "tool-call")).toMatchObject({ type: "tool-call", id: "call_1" })
      expect(events.find((event) => event.type === "tool-result")).toBeUndefined()
    }),
  )

  it.effect("preserves provider metadata when folding streamed assistant content into follow-up history", () =>
    Effect.gen(function* () {
      const bodies: unknown[] = []
      const layer = dynamicResponse((input) =>
        Effect.sync(() => {
          bodies.push(decodeJson(input.text))
          return input.respond(
            bodies.length === 1
              ? sseEvents(
                  { type: "message_start", message: { usage: { input_tokens: 5 } } },
                  { type: "content_block_start", index: 0, content_block: { type: "thinking", thinking: "" } },
                  { type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "thinking" } },
                  { type: "content_block_delta", index: 0, delta: { type: "signature_delta", signature: "sig_1" } },
                  { type: "content_block_stop", index: 0 },
                  {
                    type: "content_block_start",
                    index: 1,
                    content_block: { type: "tool_use", id: "call_1", name: "get_weather" },
                  },
                  {
                    type: "content_block_delta",
                    index: 1,
                    delta: { type: "input_json_delta", partial_json: '{"city":"Paris"}' },
                  },
                  { type: "content_block_stop", index: 1 },
                  { type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { output_tokens: 5 } },
                  { type: "message_stop" },
                )
              : sseEvents(
                  { type: "message_start", message: { usage: { input_tokens: 5 } } },
                  { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
                  { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Done." } },
                  { type: "content_block_stop", index: 0 },
                  { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } },
                  { type: "message_stop" },
                ),
            { headers: { "content-type": "text/event-stream" } },
          )
        }),
      )

      yield* TestToolRuntime.runTools({
        request: {
          ...baseRequest,
          model: languageModel({
            id: "claude-sonnet-4-5",
            provider: "anthropic",
            api: AnthropicMessages.api.with({
              baseURL: "https://api.anthropic.com/v1",
              auth: Auth.header("x-api-key", "test"),
              metadataKey: "anthropic",
            }),
          }),
        },
        tools: [get_weather],
      }).pipe(Stream.runCollect, Effect.provide(layer))

      expect(bodies[1]).toMatchObject({
        messages: [
          { role: "user" },
          {
            role: "assistant",
            content: [
              { type: "thinking", thinking: "thinking", signature: "sig_1" },
              { type: "tool_use", id: "call_1", name: "get_weather", input: { city: "Paris" } },
            ],
          },
          { role: "user", content: [{ type: "tool_result", tool_use_id: "call_1" }] },
        ],
      })
    }),
  )

  it.effect("replays encrypted OpenAI reasoning items with tool outputs", () =>
    Effect.gen(function* () {
      const bodies: unknown[] = []
      const layer = dynamicResponse((input) =>
        Effect.sync(() => {
          bodies.push(decodeJson(input.text))
          return input.respond(
            bodies.length === 1
              ? sseEvents(
                  {
                    type: "response.output_item.added",
                    item: { type: "reasoning", id: "rs_1", encrypted_content: null },
                  },
                  { type: "response.reasoning_summary_part.added", item_id: "rs_1", summary_index: 0 },
                  { type: "response.reasoning_summary_part.done", item_id: "rs_1", summary_index: 0 },
                  {
                    type: "response.output_item.done",
                    item: { type: "reasoning", id: "rs_1", encrypted_content: "encrypted-state" },
                  },
                  {
                    type: "response.output_item.added",
                    item: {
                      type: "function_call",
                      id: "item_1",
                      call_id: "call_1",
                      name: "get_weather",
                      arguments: "",
                    },
                  },
                  { type: "response.function_call_arguments.delta", item_id: "item_1", delta: '{"city":"Paris"}' },
                  {
                    type: "response.output_item.done",
                    item: {
                      type: "function_call",
                      id: "item_1",
                      call_id: "call_1",
                      name: "get_weather",
                      arguments: '{"city":"Paris"}',
                    },
                  },
                  { type: "response.completed", response: {} },
                )
              : sseEvents(
                  { type: "response.output_text.delta", item_id: "msg_1", delta: "Done." },
                  { type: "response.completed", response: {} },
                ),
            { headers: { "content-type": "text/event-stream" } },
          )
        }),
      )

      yield* TestToolRuntime.runTools({
        request: ai.request({
          model: languageModel({
            id: "gpt-5.5",
            provider: "openai",
            api: OpenAIResponses.api.with({
              baseURL: "https://api.openai.test/v1/",
              auth: Auth.bearer("test"),
              metadataKey: "openai",
            }),
          }),
          prompt: "Use the tool.",
          native: { store: false, include: ["reasoning.encrypted_content"] },
        }),
        tools: [get_weather],
      }).pipe(Stream.runCollect, Effect.provide(layer))

      expect(bodies[1]).toMatchObject({
        include: ["reasoning.encrypted_content"],
        input: [
          { role: "user" },
          { type: "reasoning", summary: [], encrypted_content: "encrypted-state" },
          { type: "function_call", call_id: "call_1", name: "get_weather" },
          { type: "function_call_output", call_id: "call_1" },
        ],
      })
    }),
  )

  it.effect("emits an error tool-result for unknown tools so the model can self-correct", () =>
    Effect.gen(function* () {
      const layer = scriptedResponses([
        sseEvents(toolCallChunk("call_1", "missing_tool", "{}"), finishChunk("tool_calls")),
        sseEvents(deltaChunk({ role: "assistant", content: "Sorry." }), finishChunk("stop")),
      ])

      const events = Array.from(
        yield* TestToolRuntime.runTools({ request: baseRequest, tools: [get_weather] }).pipe(
          Stream.runCollect,
          Effect.provide(layer),
        ),
      )

      expect(events.filter((event) => event.type === "tool-result")).toHaveLength(1)
      expect(events.find((event) => event.type === "tool-result")).toMatchObject({
        type: "tool-result",
        id: "call_1",
        name: "missing_tool",
        result: {
          type: "error",
          value: 'No tool named "missing_tool" is currently available. Please use a tool from the available tool list.',
        },
      })
    }),
  )

  it.effect("emits an error tool-result when the LLM input fails the parameters schema", () =>
    Effect.gen(function* () {
      const layer = scriptedResponses([
        sseEvents(toolCallChunk("call_1", "get_weather", '{"city":42}'), finishChunk("tool_calls")),
        sseEvents(deltaChunk({ role: "assistant", content: "Done." }), finishChunk("stop")),
      ])

      const events = Array.from(
        yield* TestToolRuntime.runTools({ request: baseRequest, tools: [get_weather] }).pipe(
          Stream.runCollect,
          Effect.provide(layer),
        ),
      )

      expect(events.filter((event) => event.type === "tool-result")).toEqual([
        expect.objectContaining({
          id: "call_1",
          name: "get_weather",
          result: { type: "error", value: expect.stringContaining("Invalid tool input") },
        }),
      ])
    }),
  )

  it.effect("emits one error tool-result when the handler returns a ToolFailure", () =>
    Effect.gen(function* () {
      const layer = scriptedResponses([
        sseEvents(toolCallChunk("call_1", "get_weather", '{"city":"FAIL"}'), finishChunk("tool_calls")),
        sseEvents(deltaChunk({ role: "assistant", content: "Sorry." }), finishChunk("stop")),
      ])

      const events = Array.from(
        yield* TestToolRuntime.runTools({ request: baseRequest, tools: [get_weather] }).pipe(
          Stream.runCollect,
          Effect.provide(layer),
        ),
      )

      expect(events.filter((event) => event.type === "tool-result")).toEqual([
        expect.objectContaining({
          id: "call_1",
          name: "get_weather",
          result: { type: "error", value: "Weather lookup failed for FAIL" },
        }),
      ])
    }),
  )

  it.effect("stops when the model finishes without requesting more tools", () =>
    Effect.gen(function* () {
      const layer = scriptedResponses([
        sseEvents(deltaChunk({ role: "assistant", content: "Done." }), finishChunk("stop")),
      ])

      const events = Array.from(
        yield* TestToolRuntime.runTools({ request: baseRequest, tools: [get_weather] }).pipe(
          Stream.runCollect,
          Effect.provide(layer),
        ),
      )

      expect(events.map((event) => event.type)).toEqual([
        "step-start",
        "text-start",
        "text-delta",
        "text-end",
        "step-finish",
        "finish",
      ])
      expect(responseOf(events)?.text).toBe("Done.")
    }),
  )

  it.effect("respects maxSteps and stops the loop", () =>
    Effect.gen(function* () {
      // Every script entry asks for another tool call. With maxSteps: 2 the
      // runtime should run at most two model rounds and then exit even though
      // the model still wants to keep going.
      const toolCallStep = sseEvents(
        toolCallChunk("call_x", "get_weather", '{"city":"Paris"}'),
        finishChunk("tool_calls"),
      )
      const layer = scriptedResponses([toolCallStep, toolCallStep, toolCallStep])

      const events = Array.from(
        yield* TestToolRuntime.runTools({ request: baseRequest, tools: [get_weather], maxSteps: 2 }).pipe(
          Stream.runCollect,
          Effect.provide(layer),
        ),
      )

      expect(events.filter((event) => event.type === "finish")).toHaveLength(1)
      expect(events.filter((event) => event.type === "step-start").map((event) => event.index)).toEqual([0, 1])
      expect(events.filter((event) => event.type === "step-finish").map((event) => event.index)).toEqual([0, 1])
    }),
  )

  it.effect("does not dispatch provider-executed tool calls", () =>
    Effect.gen(function* () {
      let streams = 0
      const layer = dynamicResponse((input) =>
        Effect.sync(() => {
          streams++
          return input.respond(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              {
                type: "content_block_start",
                index: 0,
                content_block: { type: "server_tool_use", id: "srvtoolu_abc", name: "web_search" },
              },
              {
                type: "content_block_delta",
                index: 0,
                delta: { type: "input_json_delta", partial_json: '{"query":"x"}' },
              },
              { type: "content_block_stop", index: 0 },
              {
                type: "content_block_start",
                index: 1,
                content_block: {
                  type: "web_search_tool_result",
                  tool_use_id: "srvtoolu_abc",
                  content: [{ type: "web_search_result", url: "https://example.com", title: "Example" }],
                },
              },
              { type: "content_block_stop", index: 1 },
              { type: "content_block_start", index: 2, content_block: { type: "text", text: "" } },
              { type: "content_block_delta", index: 2, delta: { type: "text_delta", text: "Done." } },
              { type: "content_block_stop", index: 2 },
              { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 8 } },
              { type: "message_stop" },
            ),
            { headers: { "content-type": "text/event-stream" } },
          )
        }),
      )
      const events = Array.from(
        yield* TestToolRuntime.runTools({
          request: {
            ...baseRequest,
            model: languageModel({
              id: "claude-sonnet-4-5",
              provider: "anthropic",
              api: AnthropicMessages.api.with({
                baseURL: "https://api.anthropic.com/v1",
                auth: Auth.header("x-api-key", "test"),
                metadataKey: "anthropic",
              }),
            }),
          },
          tools: [],
        }).pipe(Stream.runCollect, Effect.provide(layer)),
      )

      expect(streams).toBe(1)
      expect(
        events.filter((event) => event.type === "tool-result").filter((event) => event.result.type === "error"),
      ).toEqual([])
      expect(events.filter((event) => event.type === "tool-call")).toEqual([
        {
          type: "tool-call",
          id: "srvtoolu_abc",
          name: "web_search",
          input: { query: "x" },
          providerExecuted: true,
        },
      ])
      expect(responseOf(events)?.text).toBe("Done.")
    }),
  )

  it.effect("dispatches multiple tool calls in one step concurrently", () =>
    Effect.gen(function* () {
      const layer = scriptedResponses([
        sseEvents(
          deltaChunk({
            role: "assistant",
            tool_calls: [
              { index: 0, id: "c1", function: { name: "get_weather", arguments: '{"city":"Paris"}' } },
              { index: 1, id: "c2", function: { name: "get_weather", arguments: '{"city":"Tokyo"}' } },
            ],
          }),
          finishChunk("tool_calls"),
        ),
        sseEvents(deltaChunk({ role: "assistant", content: "Both done." }), finishChunk("stop")),
      ])

      const events = Array.from(
        yield* TestToolRuntime.runTools({ request: baseRequest, tools: [get_weather] }).pipe(
          Stream.runCollect,
          Effect.provide(layer),
        ),
      )

      const results = events.filter((event) => event.type === "tool-result")
      expect(results).toHaveLength(2)
      expect(results.map((event) => event.id).toSorted()).toEqual(["c1", "c2"])
    }),
  )
})
