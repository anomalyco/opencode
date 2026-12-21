import { Effect } from "effect"
import { AI, ai, Message } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region generate
export const program = Effect.gen(function* () {
  const response = yield* ai.generate({
    model: openai().model("gpt-4.1-mini"),
    system: "You are concise.",
    prompt: "Say hello in one short sentence.",
    maxTokens: 40,
    temperature: 0,
  })

  return {
    text: Message.text(response.message),
    tokens: response.usage?.totalTokens,
    reason: response.finish.reason,
  }
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
