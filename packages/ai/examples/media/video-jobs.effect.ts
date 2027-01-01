import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { xai } from "@opencode/ai/providers"

// #region video-jobs
const model = xai().video("grok-imagine-video-1.5")

export const program = Effect.gen(function* () {
  const job = yield* ai.video.start({
    model,
    prompt: "A single red balloon drifting slowly upward against a clear blue sky.",
    aspect: "16:9",
    resolution: "480p",
    duration: 2,
  })
  const status = yield* ai.video.status(model, job.id)
  if (status.status !== "completed")
    return yield* ai.video.cancel(model, job.id).pipe(
      Effect.as(status.status),
      Effect.catchReason("AI.Error", "Unsupported", () => Effect.succeed(status.status)),
    )
  const { videos } = yield* ai.video.result(model, job.id)
  return (yield* ai.media.bytes(videos[0])).byteLength
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
