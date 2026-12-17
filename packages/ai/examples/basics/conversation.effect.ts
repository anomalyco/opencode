import { Effect } from "effect"
import { AI, ai, Message } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region conversation
const model = openai().model("gpt-4.1-mini")

export const program = Effect.gen(function* () {
  const first = ai.request({
    model,
    system: "Answer in one word.",
    messages: [Message.user("My favorite color is teal. Remember it.")],
    temperature: 0,
  })
  const reply = yield* ai.generate(first)
  const second = { ...first, messages: [...first.messages, reply.message, Message.user("What is my favorite color?")] }
  return Message.text((yield* ai.generate(second)).message)
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
