import { AI, AIError } from "@opencode/ai"
import { xai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region video-jobs
  const model = xai().video("grok-imagine-video-1.5")
  const job = await ai.video.start({
    model,
    prompt: "A single red balloon drifting slowly upward against a clear blue sky.",
    aspect: "16:9",
    resolution: "480p",
    duration: 2,
  })
  // Store job.id with the provider and model ID; reading it back after a restart is the same call.

  const status = await ai.video.status(model, job.id) // "running" | "completed" | "failed" | "cancelled" | "expired"
  if (status.status !== "completed") {
    // xAI has no cancel endpoint, so `cancel` fails with an Unsupported reason before sending anything.
    await ai.video.cancel(model, job.id).catch((error) => {
      if (!(error instanceof AIError && error.reason._tag === "Unsupported")) throw error
    })
    return status.status
  }
  const { videos } = await ai.video.result(model, job.id)
  const bytes = await ai.bytes(videos[0])
  // #endregion
  await ai.dispose()
  return bytes.byteLength
}

if (import.meta.main) console.log(await main())
