import { NodeFileSystem } from "@effect/platform-node"
import { Effect } from "effect"
import { fileURLToPath } from "node:url"
import { AI, ai } from "@opencode/ai/effect"
import { assemblyai } from "@opencode/ai/providers"

// #region transcription-jobs
const model = assemblyai({ baseURL: "https://api.eu.assemblyai.com" }).transcription("universal-3-5-pro")

export const program = Effect.gen(function* () {
  const audio = yield* ai.media.file(fileURLToPath(new URL("../assets/hello.mp3", import.meta.url)))
  const job = yield* ai.transcription.start({ model, audio, diarize: true })
  const status = yield* ai.transcription.status(model, job.id)
  if (status.status !== "completed")
    return yield* ai.transcription.cancel(model, job.id).pipe(
      Effect.as(status.status),
      Effect.catchReason("AI.Error", "Unsupported", () => Effect.succeed(status.status)),
    )
  const transcript = yield* ai.transcription.result(model, job.id)
  return transcript.text
}).pipe(Effect.provide(NodeFileSystem.layer))
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
