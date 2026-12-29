import { tmpdir } from "node:os"
import * as path from "node:path"
import { fileURLToPath } from "node:url"
import { AI, Media } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region assets
  // One asset type for messages, tool results and media requests. Sniffed from magic bytes, else from the extension.
  const photo = await ai.media.file(fileURLToPath(new URL("../assets/photo.jpg", import.meta.url)))
  const bytes = await ai.media.bytes(photo)

  const same = [
    Media.bytes(bytes, "image/jpeg"),
    Media.base64(await ai.media.base64(photo), "image/jpeg"),
    Media.fromDataUrl(await ai.media.dataUrl(photo)),
  ]
  const remote = Media.url("https://example.com/receipt.png", { mediaType: "image/png" }) // downloads lazily
  const stored = Media.ref("openai", "file_123") // a provider's file handle, sent only to that provider

  let streamed = 0
  for await (const chunk of ai.media.chunks(photo)) streamed += chunk.byteLength
  const owned = await ai.media.materialize(photo) // pulls a url asset into bytes before it expires; inline assets stay as is
  await ai.media.write(owned, path.join(tmpdir(), "photo-copy.jpg"))
  // #endregion

  // #region media-prompt
  // Message media parts also take plain data: bytes, a URL, a data URL or base64.
  const description = await ai.text({
    model: openai().model("gpt-4.1-mini"),
    prompt: [
      { type: "text", text: "Describe this image in five words." },
      { type: "media", media: photo },
    ],
  })
  // #endregion
  return {
    kinds: same.map((asset) => asset.source.type),
    remote: remote.source.type,
    stored: stored.source.type,
    streamed,
    description,
  }
}

if (import.meta.main) console.log(await main())
