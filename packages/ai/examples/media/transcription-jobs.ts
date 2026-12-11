import { fileURLToPath } from "node:url"
import { AI, AIError } from "@opencode/ai"
import { assemblyai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region transcription-jobs
  // AssemblyAI is queued: `generate` and `stream` poll it for you, or manage the job yourself.
  const model = assemblyai({ baseURL: "https://api.eu.assemblyai.com" }).transcription("universal-3-5-pro")
  const audio = await ai.file(fileURLToPath(new URL("../assets/hello.mp3", import.meta.url)))

  const job = await ai.transcription.start({ model, audio, diarize: true }) // uploads the audio, then submits
  const status = await ai.transcription.status(model, job.id)
  if (status.status !== "completed") {
    // AssemblyAI has no cancel endpoint, so `cancel` fails with an Unsupported reason.
    await ai.transcription.cancel(model, job.id).catch((error) => {
      if (!(error instanceof AIError && error.reason._tag === "Unsupported")) throw error
    })
    return status.status
  }
  const transcript = await ai.transcription.result(model, job.id)
  transcript.segments // [{ text, startSeconds, endSeconds, speaker: "A" }]
  // #endregion
  await ai.dispose()
  return transcript.text
}

if (import.meta.main) console.log(await main())
