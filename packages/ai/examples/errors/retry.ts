import { AI, AIError } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region retry
  // Retry what the provider says may succeed when sent again, after the delay it asked for.
  const withRetries = async <A>(send: () => Promise<A>, attempts = 3): Promise<A> => {
    try {
      return await send()
    } catch (error) {
      if (attempts <= 1 || !(error instanceof AIError) || !error.isRetryable) throw error
      await Bun.sleep(error.retryAfterMs ?? 1000)
      return withRetries(send, attempts - 1)
    }
  }

  const answer = await withRetries(() => ai.text({ model: openai().model("gpt-4.1-mini"), prompt: "Say ok." }))
  // #endregion
  await ai.dispose()
  return answer
}

if (import.meta.main) console.log(await main())
