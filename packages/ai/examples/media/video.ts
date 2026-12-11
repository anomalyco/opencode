import { AI } from "@opencode/ai"
import { xai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region video
  const model = xai().video("grok-imagine-video-1.5")

  // Submits the job, polls it every 5 seconds (in milliseconds here) and returns the videos.
  const { videos } = await ai.video.generate(
    {
      model,
      prompt: "A single red balloon drifting slowly upward against a clear blue sky.",
      aspect: "16:9",
      resolution: "480p",
      duration: 2,
    },
    { poll: { interval: 5_000, timeout: 10 * 60_000 } },
  )
  // Finished videos are usually URLs that expire: download them with ai.write, ai.chunks or ai.materialize.
  const video = await ai.materialize(videos[0])
  // #endregion
  await ai.dispose()
  return { mediaType: video.mediaType, source: video.source.type }
}

if (import.meta.main) console.log(await main())
