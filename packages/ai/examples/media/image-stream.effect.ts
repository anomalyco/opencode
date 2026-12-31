import { Effect, Stream } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region image-stream
export const program = ai.image
  .stream({
    model: openai().image("gpt-image-2"),
    prompt: "A paper boat on a pond, flat illustration",
    native: { quality: "low", partialImages: 1, outputFormat: "jpeg", outputCompression: 30 },
  })
  .pipe(
    Stream.map((event) => event.type),
    Stream.runCollect,
  )
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
