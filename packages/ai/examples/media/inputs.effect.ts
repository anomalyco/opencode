import { NodeFileSystem } from "@effect/platform-node"
import { Effect, Stream } from "effect"
import { tmpdir } from "node:os"
import * as path from "node:path"
import { fileURLToPath } from "node:url"
import { AI, ai, Media } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region assets
const assets = Effect.gen(function* () {
  const photo = yield* ai.media.file(fileURLToPath(new URL("../assets/photo.jpg", import.meta.url)))
  const bytes = yield* ai.media.bytes(photo)
  const same = [
    Media.bytes(bytes, "image/jpeg"),
    Media.base64(yield* ai.media.base64(photo), "image/jpeg"),
    Media.fromDataUrl(yield* ai.media.dataUrl(photo)),
  ]
  const remote = Media.url("https://example.com/receipt.png", { mediaType: "image/png" })
  const stored = Media.ref("openai", "file_123")
  const streamed = yield* ai.media.chunks(photo).pipe(
    Stream.runFold(
      () => 0,
      (total, chunk) => total + chunk.byteLength,
    ),
  )
  const owned = yield* ai.media.materialize(photo)
  yield* ai.media.write(owned, path.join(tmpdir(), "photo-copy.jpg"))
  return {
    photo,
    kinds: same.map((asset) => asset.source.type),
    remote: remote.source.type,
    stored: stored.source.type,
    streamed,
  }
}).pipe(Effect.provide(NodeFileSystem.layer))
// #endregion

export const program = Effect.gen(function* () {
  const result = yield* assets
  // #region media-prompt
  const description = yield* ai.text({
    model: openai().model("gpt-4.1-mini"),
    prompt: [
      { type: "text", text: "Describe this image in five words." },
      { type: "media", media: result.photo },
    ],
  })
  // #endregion
  return { ...result, photo: undefined, description }
})

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
