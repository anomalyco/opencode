import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region image-stream
  // OpenAI's GPT image models stream previews before the final image.
  const kinds: Array<string> = []
  for await (const event of ai.image.stream({
    model: openai().image("gpt-image-2"),
    prompt: "A paper boat on a pond, flat illustration",
    native: { quality: "low", partialImages: 1, outputFormat: "jpeg", outputCompression: 30 },
  }))
    kinds.push(event.type) // "image-partial", then "image", then "finish"
  // #endregion
  await ai.dispose()
  return kinds
}

if (import.meta.main) console.log(await main())
