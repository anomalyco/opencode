import { AI } from "@opencode/ai"
import { google } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region google-interactions-image
  const model = google().image("gemini-nano-banana-3", { api: "google-interactions-images" })

  // Runs in background mode and polls automatically, so long 4K/8K or multi-layer generations never hit HTTP header timeouts.
  const first = await ai.image.generate(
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
    { poll: { interval: 5_000, timeout: 10 * 60_000 } },
  )

  // Chain a stateful follow-up edit without re-uploading the generated image.
  const edited = await ai.image.generate(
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
    { poll: { interval: 5_000, timeout: 10 * 60_000 } },
  )
  const bytes = await ai.bytes(edited.images[0])
  // #endregion
  return { mediaType: edited.images[0].mediaType, size: bytes.byteLength }
}

if (import.meta.main) console.log(await main())