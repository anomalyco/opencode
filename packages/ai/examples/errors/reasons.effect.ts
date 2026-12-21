import { Effect } from "effect"
import { AI, ai, isContextOverflow, isRetryable } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region reasons
// `Effect.catchReason` and `Effect.catchReasons` handle reasons by tag.
const unknownModel = ai.text({ model: openai().model("gpt-does-not-exist"), prompt: "Hi" }).pipe(
  Effect.catchReasons("AI.Error", {
    RateLimit: (reason) => Effect.succeed(`retry in ${reason.retryAfterMs ?? 1000}ms`),
    InvalidRequest: (reason) => Effect.succeed(`rejected: ${reason.http?.status} ${reason.code}`),
  }),
)

const badKey = ai
  .text({ model: openai({ apiKey: "sk-invalid" }).model("gpt-4.1-mini"), prompt: "Hi" })
  .pipe(
    Effect.catchTag("AI.Error", (error) =>
      Effect.succeed([`bad credentials: ${error.status}`, isRetryable(error), isContextOverflow(error)]),
    ),
  )
// #endregion

export const program = Effect.all({ unknownModel, badKey })

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
