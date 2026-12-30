import { NodeFileSystem } from "@effect/platform-node"
import { Effect, Stream } from "effect"
import { fileURLToPath } from "node:url"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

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

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
