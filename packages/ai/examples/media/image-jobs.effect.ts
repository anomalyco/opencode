import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region image-jobs
const model = openai().image("gpt-image-2")

export const program = Effect.gen(function* () {
  const job = yield* ai.image.start({ model, prompt: "A lighthouse" })
  const status = yield* ai.image.status(model, job.id)
  if (status.status === "completed") return yield* ai.image.result(model, job.id)
  return yield* ai.image.cancel(model, job.id)
}).pipe(Effect.catchReason("AI.Error", "Unsupported", (reason) => Effect.succeed(reason.operation)))
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
