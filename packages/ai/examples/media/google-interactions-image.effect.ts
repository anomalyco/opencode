import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { google } from "@opencode/ai/providers"

// #region google-interactions-image
const model = google().image("gemini-nano-banana-3", { api: "google-interactions-images" })

export const program = Effect.gen(function* () {
  const first = yield* ai.image.generate(
    {
      model,
      prompt: "A simple flat blue lighthouse centered on a plain white background.",
      aspect: "1:1",
      resolution: "1K",
      native: {
        response_format: { mime_type: "image/jpeg" },
        generation_config: { thinking_level: "minimal" },
      },
    },
    { poll: { interval: "5 seconds", timeout: "10 minutes" } },
  )

  const edited = yield* ai.image.generate(
    {
      model,
      prompt: "Add a bright yellow sun in the top right corner.",
      aspect: "1:1",
      resolution: "1K",
      native: {
        previous_interaction_id: String(first.native?.google?.interactionId),
        response_format: { mime_type: "image/jpeg" },
        generation_config: { thinking_level: "minimal" },
      },
    },
    { poll: { interval: "5 seconds", timeout: "10 minutes" } },
  )
  const bytes = yield* ai.bytes(edited.images[0])
  return { mediaType: edited.images[0].mediaType, size: bytes.byteLength }
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))