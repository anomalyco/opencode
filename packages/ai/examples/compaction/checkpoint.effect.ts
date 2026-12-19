import { Effect } from "effect"
import { AI, ai, Message } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region checkpoint
const messages = [
  Message.user("My name is Ada and I am planning a trip to Lisbon in May."),
  Message.assistant("Great choice! Lisbon in May is warm and sunny."),
  Message.user("I like seafood and old trams."),
]
const request = ai.request({ model: openai().model("gpt-5.4-mini"), messages, native: { reasoningEffort: "low" } })

export const program = Effect.gen(function* () {
  if (!ai.canCompact(request, { mechanism: "trigger" })) return yield* Effect.die("No trigger compaction")
  const result = yield* ai.compact(request, { mechanism: "trigger" })
  const next = {
    ...request,
    messages: [Message.assistant([result.checkpoint]), messages[2], Message.user("What is my name?")],
  }
  const answer = Message.text((yield* ai.generate(next)).message)
  return { responseID: result.responseID, answer }
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
