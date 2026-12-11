import { AI, AIError } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region incomplete
  // `text`, `object` and media calls return only complete answers. Any other finish fails with an Incomplete reason
  // whose `finish` says why, and `error.partial` holds what arrived.
  const partial = await ai
    .text({ model: openai().model("gpt-4.1-mini"), prompt: "Write a long poem about the sea.", maxTokens: 16 })
    .catch((error) => {
      if (error instanceof AIError && error.reason._tag === "Incomplete" && error.reason.finish.reason === "length")
        return error.partial?.text
      throw error
    })
  // #endregion
  await ai.dispose()
  return partial
}

if (import.meta.main) console.log(await main())
