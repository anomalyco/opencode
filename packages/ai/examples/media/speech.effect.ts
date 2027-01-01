import { Effect, Stream } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { deepgram } from "@opencode/ai/providers"

const model = deepgram().speech("aura-2-thalia-en")

// #region speech
export const program = Effect.gen(function* () {
  const response = yield* ai.speech.generate({
    model,
    text: "Hello from OpenCode.",
  })
  const received = yield* ai.speech.stream({ model, text: "Hello from OpenCode.", format: "pcm" }).pipe(
    Stream.runFold(
      () => 0,
      (total, event) => (event.type === "audio-delta" ? total + event.chunk.byteLength : total),
    ),
  )
  return { mediaType: response.audio.mediaType, received }
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
