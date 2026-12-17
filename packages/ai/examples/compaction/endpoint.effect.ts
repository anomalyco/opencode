import { Effect } from "effect"
import { AI, ai, Message } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region endpoint
const request = ai.request({
  model: openai().model("gpt-5.4-mini"),
  messages: [
    Message.user("My name is Ada and I am planning a trip to Lisbon in May."),
    Message.assistant("Great choice! Lisbon in May is warm and sunny."),
    Message.user("I like seafood and old trams."),
  ],
  native: { reasoningEffort: "low" },
})

export const program = Effect.gen(function* () {
  const compacted = yield* ai.compact(request)
  const next = { ...request, messages: [...compacted.replacement, Message.user("What is my name?")] }
  const answer = Message.text((yield* ai.generate(next)).message)
  return { kept: compacted.replacement.length, answer }
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
