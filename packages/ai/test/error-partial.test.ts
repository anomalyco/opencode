import { describe, expect, test } from "bun:test"
import { Effect, Schema, Stream } from "effect"
import { ai, StreamEvent, tool, Message } from "../src/effect.js"
import { AI, AIError } from "../src/index.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { OpenAI } from "../src/providers/openai.js"
import { TestLLM } from "../src/testing.js"
import { testEffect } from "./lib/effect.js"
import { handlerFetch } from "./lib/http.js"
import { sseEvents } from "./lib/sse.js"
import { languageModel } from "./lib/model.js"

const model = languageModel({ id: "fictional-model", provider: "fixture", api: OpenAIChat.api })
const it = testEffect(TestLLM.layer())
const overloaded = new AIError({ reason: new AIError.Provider({ problem: "internal", message: "Overloaded" }) })

const textThenFail = TestLLM.failAfter(
  overloaded,
  StreamEvent.stepStart({ index: 0 }),
  StreamEvent.textStart({ id: "text-0" }),
  StreamEvent.textDelta({ id: "text-0", text: "Partial answer" }),
  StreamEvent.stepFinish({
    index: 0,
    reason: "stop",
    usage: { inputTokens: 5, nonCachedInputTokens: 5, outputTokens: 2 },
  }),
)

describe("AIError.partial", () => {
  it.effect("generate keeps the output that arrived before a mid-stream failure", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(textThenFail)

      const error = yield* ai.generate({ model, prompt: "Hello" }).pipe(Effect.flip)

      expect(error.reason).toBe(overloaded.reason)
      expect(error.partial?.text).toBe("Partial answer")
    }),
  )

  it.effect("generate keeps the same error when the failure comes before any output", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.failAfter(overloaded, StreamEvent.stepStart({ index: 0 })))

      expect(yield* ai.generate({ model, prompt: "Hello" }).pipe(Effect.flip)).toBe(overloaded)
    }),
  )

  it.effect("generate with schema keeps the raw output when the token limit cuts off the forced tool call", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(
        TestLLM.complete(
          { reason: "length" },
          StreamEvent.textStart({ id: "text-0" }),
          StreamEvent.textDelta({ id: "text-0", text: "Thinking about the answer" }),
        ),
      )

      const error = yield* ai
        .generate({
          model,
          prompt: "Answer",
          schema: Schema.Struct({ answer: Schema.String }),
        })
        .pipe(Effect.flip)

      expect(error.reason).toMatchObject({ _tag: "Incomplete", finish: { reason: "length" } })
      expect(error.partial?.text).toBe("Thinking about the answer")
    }),
  )

  it.effect("stream keeps the output that arrived before a mid-stream failure", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(textThenFail)

      const error = yield* ai.stream({ model, prompt: "Hello" }).pipe(Stream.runDrain, Effect.flip)

      expect(error.reason).toBe(overloaded.reason)
      expect(error.partial?.text).toBe("Partial answer")
    }),
  )

  it.effect("loop reports only the failed step as partial", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(TestLLM.toolCall("call-1", "echo", { value: "hi" }))
      yield* client.push(textThenFail)

      const echo = tool({
        name: "echo",
        description: "Echo a value.",
        input: Schema.Struct({ value: Schema.String }),
        output: Schema.String,
        execute: ({ value }) => Effect.succeed(value),
      })
      const error = yield* ai.loop({ model, prompt: "Echo hi.", tools: [echo] }).pipe(Stream.runDrain, Effect.flip)

      expect(error.partial).toEqual({ text: "Partial answer" })
    }),
  )
})

test("AIError encodes and decodes its partial", () => {
  const error = new AIError({
    reason: new AIError.Provider({ problem: "internal", message: "Overloaded" }),
    partial: { text: "Partial answer", refusal: "No." },
  })
  const json = Schema.encodeSync(Schema.toCodecJson(AIError))(error)
  expect(Schema.decodeUnknownSync(Schema.toCodecJson(AIError))(json).partial).toEqual(error.partial)
})

describe("AIError.partial from the promise client", () => {
  test("rejects with the root-exported AIError carrying partial", async () => {
    const client = AI.make({
      fetch: handlerFetch((input) =>
        Effect.succeed(
          input.respond(
            sseEvents({ choices: [{ delta: { content: "Partial answer" } }] }, { error: { message: "Overloaded" } }),
            { headers: { "content-type": "text/event-stream" } },
          ),
        ),
      ),
    })

    const error = await client
      .generate({
        model: OpenAI.openai({ apiKey: "test" }).model("gpt-4o-mini", { api: "chat-completions" }),
        prompt: "Hello",
      })
      .catch((error: unknown) => error)

    expect(error).toBeInstanceOf(AIError)
    expect(error instanceof AIError && error.partial?.text).toBe("Partial answer")
    await client.dispose()
  })
})
