// #region docs
import { ai } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"
// #endregion
import { AI } from "@opencode/ai"

export async function main(fetch?: typeof globalThis.fetch) {
  const client = fetch ? AI.make({ fetch }) : ai
  {
    const ai = client
    // #region image
    const response = await ai.image.generate({
      model: openai().image("gpt-image-2"),
      prompt: "A small red lighthouse on a rock, flat illustration",
      aspect: "1:1",
      resolution: "1K",
      native: { quality: "low", outputFormat: "jpeg", outputCompression: 30 }, // typed from the OpenAI image model
    })
    const image = response.images[0] // a Media.Asset with owned bytes or a provider URL
    const bytes = await ai.media.bytes(image) // also ai.media.write(image, path), ai.media.base64, ai.media.dataUrl, ai.media.chunks
    // #endregion
    return { mediaType: image.mediaType, size: bytes.byteLength }
  }
}

export async function docsExample() {
  // #region docs
  const { images } = await ai.image.generate({
    model: openai().image("gpt-image-2.6-sunburst"),
    prompt: "A red lighthouse on a rock, flat illustration",
    aspect: "1:1",
  })
  await ai.media.write(images[0], "lighthouse.png")
  // #endregion
}

if (import.meta.main) console.log(await main())
