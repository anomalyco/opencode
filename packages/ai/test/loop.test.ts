import { describe, expect } from "bun:test"
import { Effect, Schema, Stream } from "effect"
import {
  ai,
  AIError,
  type LLMLoopInput,
  type LLMRequestInput,
  StreamEvent,
  tool,
  ToolFailure,
  Media,
  Message,
} from "../src/effect.js"
import { PromiseAPI } from "./lib/promise-api.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { TestLLM } from "../src/testing.js"
import { testEffect } from "./lib/effect.js"
import { languageModel } from "./lib/model.js"

const model = languageModel({ id: "fictional-model", provider: "fixture", api: OpenAIChat.api })
const it = testEffect(TestLLM.layer())

const read_file = tool({
  name: "read_file",
  description: "Read a file.",
  input: Schema.Struct({ path: Schema.String }),
  output: Schema.String,
  execute: ({ path }) =>
    path === "missing.txt" ? new ToolFailure({ message: `No such file: ${path}` }) : Effect.succeed("hello"),
})

const collect = (until?: LLMLoopInput["until"]) =>
  ai.loop({ model, prompt: "Read the file.", tools: [read_file], until }).pipe(
    Stream.runCollect,
    Effect.map((events) => Array.from(events)),
  )

describe("ai.loop", () => {
  it.effect("replaces unsupported media in the initial prompt and in later tool results", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.toolCall("call-1", "read", {}), TestLLM.text("Done.", "text-1"))
      const image = { type: "file" as const, uri: "data:image/png;base64,AAAA", mime: "image/png" }
      const audio = { type: "file" as const, uri: "data:audio/wav;base64,AAAA", mime: "audio/wav", name: "clip.wav" }
      const read = tool({
        name: "read",
        description: "Read attachments.",
        input: Schema.Struct({}),
        output: Schema.String,
        execute: () => Effect.succeed("ok"),
        toModelOutput: () => [audio, image],
      })
      yield* ai
        .loop({
          model: { ...model, modalities: { input: ["text", "image/png"], output: ["text"] } },
          prompt: { type: "media", media: Media.base64("AAAA", "audio/wav"), filename: audio.name },
          tools: [read],
        })
        .pipe(Stream.runDrain)
      const requests = yield* client.requests()
      const marker = {
        type: "text" as const,
        text: 'ERROR: Cannot read "clip.wav" (this model does not support audio input). Inform the user.',
      }
      expect(requests[0].messages[0].content).toEqual([marker])
      expect(requests[1].messages.at(-1)?.content).toMatchObject([
        { type: "tool-result", id: "call-1", result: { type: "content", value: [marker, image] } },
      ])
      expect(audio.type).toBe("file")
    }),
  )
  it.effect("runs tool calls and sends the full assistant turn back to the model", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.toolCalls(
          StreamEvent.textStart({ id: "text-1" }),
          StreamEvent.textDelta({ id: "text-1", text: "Reading." }),
          StreamEvent.textEnd({ id: "text-1" }),
          StreamEvent.toolCall({ id: "call-1", name: "read_file", input: { path: "a.txt" } }),
        ),
        TestLLM.text("The file says hello.", "text-2"),
      )

      const events = yield* collect()
      const requests = yield* client.requests()

      expect(requests[0].tools.map((tool) => tool.name)).toEqual(["read_file"])
      expect(requests[1].messages.map((message) => message.role)).toEqual(["user", "assistant", "tool"])
      expect(requests[1].messages[1].content).toEqual([
        expect.objectContaining({ type: "text", text: "Reading." }),
        expect.objectContaining({ type: "tool-call", id: "call-1", name: "read_file", input: { path: "a.txt" } }),
      ])
      expect(requests[1].messages[2].content).toEqual([
        expect.objectContaining({ type: "tool-result", id: "call-1", result: { type: "text", value: "hello" } }),
      ])
      expect(events.filter((event) => event.type === "tool-result")).toEqual([
        expect.objectContaining({ id: "call-1", result: { type: "text", value: "hello" } }),
      ])
      expect(events.filter((event) => event.type === "step-start").map((event) => event.index)).toEqual([0, 1])
      expect(events.filter((event) => event.type === "step-finish").map((event) => event.index)).toEqual([0, 1])
      expect(events.filter((event) => event.type === "finish")).toHaveLength(1)
      expect(events.at(-1)?.type).toBe("finish")
    }),
  )

  it.effect("ends with one finish carrying the final reason and usage summed across steps", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.complete(
          {
            reason: "tool-calls",
            usage: { inputTokens: 10, outputTokens: 4, contextTokens: 10, cost: { usd: 0.5, source: "provider" } },
          },
          StreamEvent.toolCall({ id: "call-1", name: "read_file", input: { path: "a.txt" } }),
        ),
        TestLLM.complete(
          { reason: "stop", usage: { inputTokens: 20, outputTokens: 6, contextTokens: 20 } },
          StreamEvent.textDelta({ id: "text-1", text: "Done." }),
        ),
      )

      const events = yield* collect()

      expect(events.filter((event) => event.type === "step-finish").map((event) => event.usage?.inputTokens)).toEqual([
        10, 20,
      ])
      const finishes = events.filter((event) => event.type === "finish")
      expect(finishes).toHaveLength(1)
      expect(events.at(-1)).toBe(finishes[0])
      expect(finishes[0].reason).toBe("stop")
      expect(finishes[0].usage).toMatchObject({
        inputTokens: 30,
        outputTokens: 10,
        contextTokens: 20,
        cost: { usd: 0.5, source: "provider" },
      })
    }),
  )

  it.effect("sends a failing tool back to the model as an error result", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.toolCall("call-1", "read_file", { path: "missing.txt" }),
        TestLLM.text("That file does not exist.", "text-1"),
      )

      const events = yield* collect()
      const requests = yield* client.requests()

      expect(events.filter((event) => event.type === "tool-result")).toEqual([
        expect.objectContaining({ id: "call-1", result: { type: "error", value: "No such file: missing.txt" } }),
      ])
      expect(events.filter((event) => event.type.startsWith("tool-") && event.type !== "tool-call")).toHaveLength(1)
      expect(requests[1].messages[2].content).toEqual([
        expect.objectContaining({ result: { type: "error", value: "No such file: missing.txt" } }),
      ])
      expect(events.filter((event) => event.type === "text-delta").map((event) => event.text)).toEqual([
        "That file does not exist.",
      ])
    }),
  )

  it.effect("runs Promise tools, projects toModelOutput and fails on a value that breaks the output schema", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      const add = PromiseAPI.tool({
        name: "add",
        description: "Add two numbers.",
        input: Schema.Struct({ a: Schema.Number, b: Schema.Number }),
        output: Schema.Number,
        execute: async ({ a, b }) => (a < 0 ? "negative" : a + b) as number,
        toModelOutput: ({ output }) => [{ type: "text", text: `sum=${output}` }],
      })
      yield* client.push(TestLLM.toolCall("call-1", "add", { a: 2, b: 3 }), TestLLM.text("Done.", "text-1"))

      const events = yield* ai.loop({ model, prompt: "Add.", tools: [add] }).pipe(Stream.runCollect)
      expect(Array.from(events).filter((event) => event.type === "tool-result")).toEqual([
        expect.objectContaining({ id: "call-1", result: { type: "text", value: "sum=5" } }),
      ])

      yield* client.push(TestLLM.toolCall("call-2", "add", { a: -1, b: 0 }), TestLLM.text("Done.", "text-2"))
      const error = yield* ai.loop({ model, prompt: "Add.", tools: [add] }).pipe(Stream.runCollect, Effect.flip)
      expect(error.reason._tag).toBe("InvalidOutput")
      expect(error.message).toContain("Tool add returned a value that doesn't match its output schema")
      expect(error.isRetryable).toBe(false)
      // The broken value never reaches the model.
      expect(yield* client.requests()).toHaveLength(3)
    }),
  )

  it.effect("stops when until returns true without running that step's tools", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.always(TestLLM.toolCall("call-1", "read_file", { path: "a.txt" }))
      const seen: number[] = []

      const events = yield* collect(({ steps }) => {
        seen.push(steps.length)
        expect(Message.toolCalls(steps[steps.length - 1].message).map((call) => call.id)).toEqual(["call-1"])
        return steps.length >= 2
      })

      expect(seen).toEqual([1, 2])
      expect(yield* client.requests()).toHaveLength(2)
      expect(events.filter((event) => event.type === "tool-result")).toHaveLength(1)
      expect(events.at(-1)?.type).toBe("finish")
    }),
  )
  it.effect("sends unparseable tool input back to the model as an error result and continues", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.toolCalls(StreamEvent.toolInputError({ id: "call-1", name: "read_file", raw: '{"path": "a.txt"' })),
        TestLLM.toolCall("call-2", "read_file", { path: "a.txt" }),
        TestLLM.text("The file says hello.", "text-1"),
      )

      const events = yield* collect()
      const requests = yield* client.requests()
      const error = {
        type: "error",
        value: 'Invalid tool arguments: the input is not valid JSON. Received: {"path": "a.txt"',
      } as const

      expect(requests).toHaveLength(3)
      expect(requests[1].messages[1].content).toEqual([
        expect.objectContaining({ type: "tool-call", id: "call-1", name: "read_file", input: {} }),
      ])
      expect(requests[1].messages[2].content).toEqual([
        expect.objectContaining({ type: "tool-result", id: "call-1", result: error }),
      ])
      expect(events.filter((event) => event.type === "tool-result").map((event) => event.result)).toEqual([
        error,
        { type: "text", value: "hello" },
      ])
    }),
  )

  it.effect("stops at the output token limit without running the step's tool calls", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.complete(
          { reason: "length" },
          StreamEvent.toolCall({ id: "call-1", name: "read_file", input: { path: "a.txt" } }),
          StreamEvent.toolInputError({ id: "call-2", name: "read_file", raw: '{"path": "b' }),
        ),
      )

      const events = yield* collect()

      expect(yield* client.requests()).toHaveLength(1)
      expect(events.filter((event) => event.type === "tool-result")).toHaveLength(0)
      expect(events.at(-1)).toEqual(expect.objectContaining({ type: "finish", reason: "length" }))
    }),
  )

  it.effect("forces the caller's toolChoice on the first step only", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.toolCall("call-1", "read_file", { path: "a.txt" }),
        TestLLM.text("The file says hello.", "text-1"),
      )

      yield* ai
        .loop({
          model,
          prompt: "Read the file.",
          tools: [read_file],
          toolChoice: { type: "required", disableParallelToolUse: true },
        })
        .pipe(Stream.runDrain)
      const requests = yield* client.requests()

      expect(requests.map((request) => ({ ...request.toolChoice }))).toEqual([
        { type: "required", disableParallelToolUse: true },
        { type: "auto", disableParallelToolUse: true },
      ])
    }),
  )

  it.effect("ends each step without reading its tool-input deltas' partial input", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      let reads = 0
      // ToolStream's deltas parse every argument received so far on each `input` read, so reading them all is quadratic.
      const deltas = Array.from({ length: 100 }, () => ({
        ...StreamEvent.toolInputDelta({ id: "call-1", name: "read_file", text: "a" }),
        get input() {
          reads++
          return {}
        },
      }))
      yield* client.push(
        TestLLM.toolCalls(
          StreamEvent.toolInputStart({ id: "call-1", name: "read_file" }),
          ...deltas,
          StreamEvent.toolCall({ id: "call-1", name: "read_file", input: { path: "a.txt" } }),
        ),
        TestLLM.text("Done.", "text-1"),
      )

      const events = yield* collect()

      expect(reads).toBe(0)
      expect(events.filter((event) => event.type === "tool-input-delta")).toHaveLength(100)
    }),
  )

  it.effect("fails without running tools when a step's stream fails", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.failAfter(
          new AIError({ reason: new AIError.Provider({ problem: "internal", message: "Overloaded" }) }),
          StreamEvent.stepStart({ index: 0 }),
          StreamEvent.toolCall({ id: "call-1", name: "read_file", input: { path: "a.txt" } }),
        ),
      )

      const error = yield* collect().pipe(Effect.flip)

      expect(yield* client.requests()).toHaveLength(1)
      expect(error.reason.message).toBe("Overloaded")
      expect(error.partial).toEqual({ text: "" })
    }),
  )

  it.effect("sends tools in array order, after wire entries given before them", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.text("Done.", "text-1"))
      const search = tool({ name: "search", description: "Search.", input: Schema.String })

      yield* ai.generate({
        model,
        prompt: "Hi.",
        tools: [{ name: "hosted", description: "Hosted.", inputSchema: {} }, read_file, search],
      })

      expect((yield* client.requests())[0].tools.map((tool) => tool.name)).toEqual(["hosted", "read_file", "search"])
    }),
  )

  it.effect("fails the request when two tools share a name", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      const copy = tool({ name: "read_file", description: "Read again.", input: Schema.String })
      const loop = yield* ai
        .loop({ model, prompt: "Hi.", tools: [read_file, read_file] })
        .pipe(Stream.runDrain, Effect.flip)
      const generate = yield* ai.generate({ model, prompt: "Hi.", tools: [read_file, copy] }).pipe(Effect.flip)

      const requestError = (() => {
        try {
          ai.request({ model, prompt: "Hi.", tools: [read_file, copy] })
          return undefined
        } catch (error) {
          return error
        }
      })()
      const nestedError = (() => {
        try {
          ai.request({
            model,
            prompt: "Hi.",
            tools: [
              {
                type: "namespace",
                name: "crm",
                description: "CRM tools",
                tools: [
                  { name: "lookup", description: "first", inputSchema: {} },
                  { name: "lookup", description: "second", inputSchema: {} },
                ],
              },
            ],
          })
          return undefined
        } catch (error) {
          return error
        }
      })()
      // A top-level tool and a namespace may still share a name.
      expect(
        ai.request({
          model,
          prompt: "Hi.",
          tools: [
            { name: "crm", description: "Top-level CRM tool", inputSchema: {} },
            {
              type: "namespace",
              name: "crm",
              description: "CRM tools",
              tools: [{ name: "lookup", description: "lookup", inputSchema: {} }],
            },
          ],
        }).tools,
      ).toHaveLength(2)

      expect(loop.reason).toMatchObject({ _tag: "InvalidRequest", message: "Duplicate tool name: read_file" })
      expect(generate.reason).toMatchObject({ _tag: "InvalidRequest", message: "Duplicate tool name: read_file" })
      expect(requestError).toBeInstanceOf(AIError)
      expect((requestError as AIError).reason).toMatchObject({
        _tag: "InvalidRequest",
        message: "Duplicate tool name: read_file",
      })
      expect(nestedError).toBeInstanceOf(AIError)
      expect((nestedError as AIError).reason).toMatchObject({
        _tag: "InvalidRequest",
        message: "Duplicate tool name: crm.lookup",
      })
      expect(yield* client.requests()).toHaveLength(0)
    }),
  )

  it.effect("fails untyped input that has neither or both of prompt and messages", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      const untyped = (input: object) => input as LLMRequestInput
      const message = "Pass exactly one of `prompt` or `messages`, not both or neither"
      const neither = yield* ai.generate(untyped({ model })).pipe(Effect.flip)
      const both = yield* ai
        .loop({ ...untyped({ model, prompt: "Hi.", messages: [] }), tools: [read_file] })
        .pipe(Stream.runDrain, Effect.flip)

      expect(neither.reason).toMatchObject({ _tag: "InvalidRequest", message })
      expect(both.reason).toMatchObject({ _tag: "InvalidRequest", message })
      expect(() => ai.request(untyped({ model, system: "Be brief." }))).toThrow(message)
      expect(yield* client.requests()).toHaveLength(0)
    }),
  )
})

describe("ai.collect", () => {
  it.effect("folds a stream into one step whose finish carries the message and usage", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.textWithUsage("Hello.", "text-1", 7))

      const events = Array.from(yield* ai.stream({ model, prompt: "Say hello." }).pipe(Stream.runCollect))
      const finish = events.find((event) => event.type === "finish")
      expect(finish?.message?.content).toEqual([expect.objectContaining({ type: "text", text: "Hello." })])
      expect(finish?.usage?.inputTokens).toBe(7)

      yield* client.push(TestLLM.textWithUsage("Hello.", "text-1", 7))
      const result = yield* ai.collect(ai.stream({ model, prompt: "Say hello." }))
      expect(Message.text(result.message)).toBe("Hello.")
      expect(result.steps).toHaveLength(1)
      expect(result.messages).toEqual([result.steps[0].message])
      expect(result.message).toBe(result.steps[0].message)
      expect(result.steps[0].usage?.inputTokens).toBe(7)
      expect(result.steps[0].finish).toEqual({ reason: "stop" })
      expect(finish?.message?.content).toEqual(result.steps[0].message.content)
      expect(result.usage?.inputTokens).toBe(7)
      expect(result.finish.reason).toBe("stop")
    }),
  )

  it.effect("folds a loop into its steps, one message per step and tool result, and the total usage", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.complete(
          { reason: "tool-calls", usage: { inputTokens: 10 } },
          StreamEvent.textStart({ id: "text-1" }),
          StreamEvent.textDelta({ id: "text-1", text: "Reading." }),
          StreamEvent.textEnd({ id: "text-1" }),
          StreamEvent.toolCall({ id: "call-1", name: "read_file", input: { path: "a.txt" } }),
        ),
        TestLLM.complete(
          { reason: "stop", usage: { inputTokens: 20 } },
          StreamEvent.textDelta({ id: "text-2", text: "The file says hello." }),
        ),
      )

      const result = yield* ai.collect(ai.loop({ model, prompt: "Read the file.", tools: [read_file] }))
      const requests = yield* client.requests()

      expect(Message.text(result.message)).toBe("The file says hello.")
      expect(result.steps.map((step) => Message.text(step.message))).toEqual(["Reading.", "The file says hello."])
      expect(result.steps.map((step) => step.usage?.inputTokens)).toEqual([10, 20])
      expect(result.usage?.inputTokens).toBe(30)
      expect(result.messages.map((message) => message.role)).toEqual(["assistant", "tool", "assistant"])
      // The first two messages are exactly what the loop sent back for the second step.
      expect(result.messages.slice(0, 2)).toEqual(requests[1].messages.slice(1))
    }),
  )

  it.effect("gives each error result for unparseable tool input its call, as the loop sent it", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.toolCalls(StreamEvent.toolInputError({ id: "call-1", name: "read_file", raw: '{"path": "a.txt"' })),
        TestLLM.text("Sorry.", "text-1"),
      )

      const result = yield* ai.collect(ai.loop({ model, prompt: "Read the file.", tools: [read_file] }))
      const requests = yield* client.requests()

      expect(result.messages.map((message) => message.role)).toEqual(["assistant", "tool", "assistant"])
      expect(result.messages[0].content).toEqual([
        expect.objectContaining({ type: "tool-call", id: "call-1", name: "read_file", input: {} }),
      ])
      expect(result.messages.slice(0, 2)).toEqual(requests[1].messages.slice(1))
    }),
  )

  it.effect("fails when the stream ends without a finish event", () =>
    Effect.gen(function* () {
      const error = yield* ai.collect(Stream.make(StreamEvent.stepStart({ index: 0 }))).pipe(Effect.flip)
      expect(error.reason).toMatchObject({ _tag: "Provider", problem: "incomplete-stream" })
    }),
  )
})

describe("ai.text", () => {
  it.effect("returns the answer alone", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.text("Hello.", "text-1"))

      expect(yield* ai.text({ model, prompt: "Say hello." })).toBe("Hello.")
    }),
  )

  it.effect("rejects built requests and tools at runtime without sending", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      const built = ai.request({ model, prompt: "Say hello." })
      const withTools = ai.request({ model, prompt: "Say hello.", tools: [read_file] })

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
        ai.text({ model, messages: [Message.tools({ add: [read_file] }), Message.user("Say hello.")] }),
        ai.text({ model, messages: [Message.make(Message.tools({ add: [read_file] })), Message.user("Say hello.")] }),
      ]
      for (const call of cases) {
        const error = yield* call.pipe(Effect.flip)
        expect(error.reason._tag).toBe("InvalidRequest")
        expect(error.message).toContain("ai.generate")
      }
      expect(yield* client.requests()).toHaveLength(0)
    }),
  )

  it.effect("returns only a complete answer, even an empty one, and fails on any other stop", () =>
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
})
