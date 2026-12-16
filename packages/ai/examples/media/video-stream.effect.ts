import { Effect, Stream } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { xai } from "@opencode/ai/providers"

// #region video-stream
export const program = ai.video
  .stream(
    {
      model: xai().video("grok-imagine-video-1.5"),
      prompt: "A single red balloon drifting slowly upward against a clear blue sky.",
      aspect: "16:9",
      resolution: "480p",
      duration: 2,
    },
    { poll: { interval: "5 seconds" } },
  )
  .pipe(
    Stream.map((event) => event.type),
    Stream.runCollect,
  )
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
