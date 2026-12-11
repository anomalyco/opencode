import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region image
  const response = await ai.image.generate({
    model: openai().image("gpt-image-2"),
    prompt: "A small red lighthouse on a rock, flat illustration",
    aspect: "1:1",
    resolution: "1K",
    native: { quality: "low", outputFormat: "jpeg", outputCompression: 30 }, // typed from the OpenAI image model
  })
  const image = response.images[0] // a Media.Asset with owned bytes or a provider URL
  const bytes = await ai.bytes(image) // also ai.write(image, path), ai.base64, ai.dataUrl, ai.chunks
  // #endregion
  await ai.dispose()
  return { mediaType: image.mediaType, size: bytes.byteLength }
}

if (import.meta.main) console.log(await main())
