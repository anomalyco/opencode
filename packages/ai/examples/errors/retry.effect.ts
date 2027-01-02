import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region retry
const send = ai.text({ model: openai().model("gpt-4.1-mini"), prompt: "Say ok." })

// Retry a rate limit once, after the delay the provider asked for.
export const program = send.pipe(
  Effect.catchReason("AI.Error", "RateLimit", (reason) =>
    Effect.sleep(reason.retryAfterMs ?? 1000).pipe(Effect.andThen(send)),
  ),
)
// #endregion

export function docsExample() {
  // #region docs
  const send = ai.text({ model: openai().model("gpt-6-luna"), prompt: "Say ok." })

  // Retry a rate limit once, after the delay the provider asked for.
  const program = send.pipe(
    Effect.catchReason("AI.Error", "RateLimit", (reason) =>
      Effect.sleep(reason.retryAfterMs ?? 1000).pipe(Effect.andThen(send)),
    ),
  )
  // #endregion
  return program
}

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
