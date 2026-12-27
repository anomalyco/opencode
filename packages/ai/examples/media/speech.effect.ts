import { Effect, Stream } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

const model = openai().speech("gpt-4o-mini-tts")

// #region speech
export const program = Effect.gen(function* () {
  const response = yield* ai.speech.generate({
    model,
    text: "Hello from OpenCode.",
    voice: "coral",
    format: "mp3",
    instructions: "Warm and unhurried.",
  })
  const received = yield* ai.speech.stream({ model, text: "Hello from OpenCode.", voice: "coral", format: "pcm" }).pipe(
    Stream.runFold(
      () => 0,
      (total, event) => (event.type === "audio-delta" ? total + event.chunk.byteLength : total),
    ),
  )
  return { mediaType: response.audio.mediaType, received }
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
