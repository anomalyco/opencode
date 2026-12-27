import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region incomplete
export const program = ai
  .text({ model: openai().model("gpt-4.1-mini"), prompt: "Write a long poem about the sea.", maxTokens: 16 })
  .pipe(
    Effect.catchReason("AI.Error", "Incomplete", (reason, error) =>
      reason.finish.reason === "length" ? Effect.succeed(error.partial?.text) : Effect.fail(error),
    ),
  )
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
