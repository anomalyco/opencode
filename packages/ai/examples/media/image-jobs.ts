import { AI, AIError } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region image-jobs
  // Queued image routes take the same job calls as video. No shipped image route is queued yet, so each one fails
  // with an `Unsupported` reason before sending anything.
  const model = openai().image("gpt-image-2")
  const outcome = await ai.image.start({ model, prompt: "A lighthouse" }).then(
    async (job) => {
      const status = await ai.image.status(model, job.id)
      if (status.status === "completed") return ai.image.result(model, job.id)
      return ai.image.cancel(model, job.id)
    },
    (error) =>
      error instanceof AIError && error.reason._tag === "Unsupported" ? error.reason.operation : Promise.reject(error),
  )
  // #endregion
  await ai.dispose()
  return outcome
}

if (import.meta.main) console.log(await main())
