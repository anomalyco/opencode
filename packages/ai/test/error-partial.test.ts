import { describe, expect, test } from "bun:test"
import { Effect, Layer, Schema, Stream } from "effect"
import { ai, LanguageModel, StreamEvent, ProviderInternalError, tool, Message } from "../src/effect.js"
import { AI, AIError } from "../src/index.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { OpenAI } from "../src/providers.js"
import { RequestExecutor } from "../src/route/executor.js"
import { TestLLM } from "../src/testing.js"
import { testEffect } from "./lib/effect.js"
import { handlerLayer } from "./lib/http.js"
import { sseEvents } from "./lib/sse.js"

const model = LanguageModel.make({ id: "fictional-model", provider: "fixture", api: OpenAIChat.api })
const it = testEffect(TestLLM.testLayer())
const overloaded = new AIError({ reason: new ProviderInternalError({ message: "Overloaded" }) })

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
      expect(error.partial && Message.text(error.partial.message)).toBe("Partial answer")
      expect(error.partial?.message.content).toEqual([{ type: "text", text: "Partial answer" }])
      expect(error.partial?.usage?.outputTokens).toBe(2)
      expect(error.partial?.finish).toEqual({ reason: "error" })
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

      expect(error.message).toContain("token limit")
      expect(error.partial && Message.text(error.partial.message)).toBe("Thinking about the answer")
      expect(error.partial?.finish?.reason).toBe("length")
    }),
  )

  it.effect("stream keeps the output that arrived before a mid-stream failure", () =>
    Effect.gen(function* () {
      const client = yield* TestLLM.Test
      yield* client.push(textThenFail)

      const error = yield* ai.stream({ model, prompt: "Hello" }).pipe(Stream.runDrain, Effect.flip)

      expect(error.reason).toBe(overloaded.reason)
      expect(error.partial && Message.text(error.partial.message)).toBe("Partial answer")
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

      expect(error.partial && Message.text(error.partial.message)).toBe("Partial answer")
      expect(error.partial && Message.toolCalls(error.partial.message)).toEqual([])
    }),
  )
})

describe("AIError.partial from the promise client", () => {
  test("rejects with the root-exported AIError carrying partial", async () => {
    const client = AI.make({
      layer: RequestExecutor.layer.pipe(
        Layer.provide(
          handlerLayer((input) =>
            Effect.succeed(
              input.respond(
                sseEvents(
                  { choices: [{ delta: { content: "Partial answer" } }] },
                  { error: { message: "Overloaded" } },
                ),
                { headers: { "content-type": "text/event-stream" } },
              ),
            ),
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
    expect(error instanceof AIError && error.partial && Message.text(error.partial.message)).toBe("Partial answer")
    await client.dispose()
  })
})
