// #region docs
import { NodeFileSystem } from "@effect/platform-node"
import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"
// #endregion

// #region image
export const program = Effect.gen(function* () {
  const response = yield* ai.image.generate({
    model: openai().image("gpt-image-2"),
    prompt: "A small red lighthouse on a rock, flat illustration",
    aspect: "1:1",
    resolution: "1K",
    native: { quality: "low", outputFormat: "jpeg", outputCompression: 30 },
  })
  const image = response.images[0]
  const bytes = yield* ai.media.bytes(image)
  return { mediaType: image.mediaType, size: bytes.byteLength }
})
// #endregion

export async function docsExample() {
  // #region docs
  const program = Effect.gen(function* () {
    const { images } = yield* ai.image.generate({
      model: openai().image("gpt-image-2.6-sunburst"),
      prompt: "A red lighthouse on a rock, flat illustration",
      aspect: "1:1",
    })
    yield* ai.media.write(images[0], "lighthouse.png")
  })

  await Effect.runPromise(program.pipe(Effect.provide([AI.layerFetch, NodeFileSystem.layer])))
  // #endregion
}

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
