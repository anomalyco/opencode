// #region docs
import { NodeFileSystem } from "@effect/platform-node"
import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"
// #endregion
import { Stream } from "effect"
import { fileURLToPath } from "node:url"

// #region transcription
const model = openai().transcription("gpt-4o-mini-transcribe")

export const program = Effect.gen(function* () {
  // `ai.media.file` needs an Effect `FileSystem`.
  const audio = yield* ai.media.file(fileURLToPath(new URL("../assets/hello.mp3", import.meta.url)))
  const { text } = yield* ai.transcription.generate({ model, audio, language: "en" })
  const streamed = yield* ai.transcription.stream({ model, audio, language: "en" }).pipe(
    Stream.filter((event) => event.type === "text-delta"),
    Stream.map((event) => event.text),
    Stream.mkString,
  )
  return { text, streamed }
}).pipe(Effect.provide(NodeFileSystem.layer))
// #endregion

export async function docsExample() {
  // #region docs
  const program = Effect.gen(function* () {
    const audio = yield* ai.media.file("./hello.mp3")
    const { text } = yield* ai.transcription.generate({
      model: openai().transcription("gpt-4o-mini-transcribe"),
      audio,
      language: "en",
    })
    return text
  })

  const text = await Effect.runPromise(program.pipe(Effect.provide([AI.layerFetch, NodeFileSystem.layer])))
  console.log(text)
  // #endregion
}

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
