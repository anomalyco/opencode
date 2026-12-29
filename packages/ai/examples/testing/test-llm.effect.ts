// #region test-llm
import { Effect } from "effect"
import { ai, Message } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"
import { TestLLM } from "@opencode/ai/testing"
// #endregion
import { Schema } from "effect"
import { AIError, StreamEvent, tool } from "@opencode/ai/effect"

// #region test-llm
const model = openai().model("gpt-4.1-mini")

// Code under test: it only needs `AI`.
const greet = (name: string) =>
  ai.generate({ model, prompt: `Greet ${name}.` }).pipe(Effect.map((response) => Message.text(response.message)))

// A scripted `AI` for tests: queue responses, then inspect the requests the code sent.
const greetings = Effect.gen(function* () {
  const test = yield* TestLLM.Test
  yield* test.push(TestLLM.text("Hello, Ada!", "text-1"))
  yield* test.always(TestLLM.textWithUsage("Hello again!", "text-2", 12)) // after the queue runs out

  const first = yield* greet("Ada")
  const second = yield* greet("Grace")
  const requests = yield* test.requests()
  return { first, second, prompts: requests.map((request) => Message.text(request.messages[0])) }
}).pipe(Effect.provide(TestLLM.layer()))
// #endregion

// #region test-llm-tools
// Script a tool call, then the answer; `loop` runs the real tool in between.
const weather = tool({
  name: "weather",
  description: "Get the weather.",
  input: Schema.Struct({ city: Schema.String }),
  execute: ({ city }) => Effect.succeed(`${city}: 18°C`),
})
const loop = Effect.gen(function* () {
  const test = yield* TestLLM.Test
  yield* test.push(
    TestLLM.toolCall("call-1", "weather", { city: "Paris" }),
    TestLLM.stop(StreamEvent.textDelta({ id: "text-1", text: "It's 18°C." })),
  )
  const result = yield* ai.loop({ model, prompt: "Weather in Paris?", tools: [weather] }).pipe(StreamEvent.collect)
  return result.steps.map((step) => step.finish.reason) // ["tool-calls", "stop"]
}).pipe(Effect.provide(TestLLM.layer()))
// #endregion

// #region test-llm-failures
// Fail a stream after some output, or finish with any reason and usage.
const failures = Effect.gen(function* () {
  const test = yield* TestLLM.Test
  const overloaded = new AIError({ reason: new AIError.Provider({ message: "Overloaded", problem: "internal" }) })
  yield* test.push(
    TestLLM.failAfter(overloaded, StreamEvent.textDelta({ id: "text-1", text: "Partial" })),
    TestLLM.complete(
      { reason: "length", usage: { outputTokens: 16 } },
      StreamEvent.textDelta({ id: "text-2", text: "Cut" }),
    ),
    TestLLM.toolCalls(StreamEvent.toolCall({ id: "call-1", name: "weather", input: { city: "Rome" } })),
    // Never finishes, for testing timeouts and interruption.
    TestLLM.hangAfter(StreamEvent.textDelta({ id: "text-3", text: "Thinking" })),
  )
  const failed = yield* greet("Ada").pipe(Effect.catchTag("AI.Error", (error) => Effect.succeed(error.reason._tag)))
  const cut = yield* ai.generate({ model, prompt: "Write a poem." })
  const called = yield* ai.generate({ model, prompt: "Weather in Rome?", tools: [weather] })
  const hung = yield* greet("Grace").pipe(Effect.timeoutOption("10 millis"))
  return { failed, cut: cut.finish.reason, called: Message.toolCalls(called.message).length, hung: hung._tag }
}).pipe(Effect.provide(TestLLM.layer()))
// #endregion

export const program = Effect.all({ greetings, loop, failures })

if (import.meta.main) console.log(await Effect.runPromise(program))
