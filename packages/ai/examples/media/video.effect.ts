// #region docs
import { NodeFileSystem } from "@effect/platform-node"
import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { xai } from "@opencode/ai/providers"
// #endregion

// #region video
const model = xai().video("grok-imagine-video-1.5")

export const program = Effect.gen(function* () {
  // Times are a Duration input in the Effect API.
  const { videos } = yield* ai.video.generate(
    {
      model,
      prompt: "A single red balloon drifting slowly upward against a clear blue sky.",
      aspect: "16:9",
      resolution: "480p",
      duration: 2,
    },
    { poll: { interval: "5 seconds", timeout: "10 minutes" } },
  )
  const video = yield* ai.media.materialize(videos[0])
  return { mediaType: video.mediaType, source: video.source.type }
})
// #endregion

export async function docsExample() {
  // #region docs
  const program = Effect.gen(function* () {
    const { videos } = yield* ai.video.generate(
      {
        model: xai().video("grok-imagine-video-1.5"),
        prompt: "A red balloon drifting up against a blue sky.",
        aspect: "16:9",
        duration: 2,
      },
      { poll: { interval: "5 seconds", timeout: "10 minutes" } },
    )
    yield* ai.media.write(videos[0], "balloon.mp4")
  })

  await Effect.runPromise(program.pipe(Effect.provide([AI.layerFetch, NodeFileSystem.layer])))
  // #endregion
}

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
