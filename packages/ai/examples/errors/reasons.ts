import { AI, AIError, isContextOverflow, isRetryable } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region reasons
  // Every failure is an AIError; `reason` is a tagged union with the fields that failure carries.
  const describe = (error: unknown) => {
    if (!(error instanceof AIError)) throw error
    const reason = error.reason
    switch (reason._tag) {
      case "RateLimit":
        return `retry in ${reason.retryAfterMs ?? 1000}ms`
      case "InvalidRequest":
        return `rejected: ${reason.http?.status} ${reason.code}` // e.g. 404 model_not_found
      case "Authentication":
        return `bad credentials: ${error.status}` // error.status, .code and .retryAfterMs read the reason
      default:
        return reason._tag
    }
  }

  const unknownModel = await ai.text({ model: openai().model("gpt-does-not-exist"), prompt: "Hi" }).catch(describe)
  const badKey = await ai.text({ model: openai({ apiKey: "sk-invalid" }).model("gpt-4.1-mini"), prompt: "Hi" }).catch(
    (error) => [describe(error), isRetryable(error), isContextOverflow(error)], // false for anything but an AIError too
  )
  // #endregion
  await ai.dispose()
  return { unknownModel, badKey }
}

if (import.meta.main) console.log(await main())
