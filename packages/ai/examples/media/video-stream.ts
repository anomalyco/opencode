import { AI } from "@opencode/ai"
import { xai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region video-stream
  // Progress while the job runs, then one `video` event per video and `finish`.
  const events: Array<string> = []
  for await (const event of ai.video.stream(
    {
      model: xai().video("grok-imagine-video-1.5"),
      prompt: "A single red balloon drifting slowly upward against a clear blue sky.",
      aspect: "16:9",
      resolution: "480p",
      duration: 2,
    },
    { poll: { interval: 5_000 } },
  )) {
    if (event.type === "generation-progress") console.log(event.progress)
    events.push(event.type)
  }
  // #endregion
  await ai.dispose()
  return events
}

if (import.meta.main) console.log(await main())
