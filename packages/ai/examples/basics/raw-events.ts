import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region raw-events
  // `includeRaw` adds every provider frame as a `raw` event, before the events parsed from it.
  const frames: Array<unknown> = []
  for await (const event of ai.stream({ model: openai().model("gpt-4.1-mini"), prompt: "Say hi.", includeRaw: true }))
    if (event.type === "raw") frames.push(event.data)
  // #endregion
  await ai.dispose()
  return frames.length
}

if (import.meta.main) console.log(await main())
