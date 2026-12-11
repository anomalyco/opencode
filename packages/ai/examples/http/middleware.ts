import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  // #region client
  // `fetch` sends every request and download; client-wide `middleware` runs on each one with web Request/Response.
  const ai = AI.make({
    fetch,
    middleware: async (request, next) => {
      request.headers.set("x-team", "search")
      return next(request)
    },
  })
  // #endregion
  const model = openai().model("gpt-4.1-mini")

  // #region per-call
  // Per-call middleware runs inside the client's, on every request the call makes.
  const statuses: Array<number> = []
  const answer = await ai.text(
    { model, prompt: "Say ok." },
    {
      middleware: async (request, next) => {
        const response = await next(request)
        statuses.push(response.status)
        return response
      },
    },
  )
  // #endregion
  await ai.dispose()
  return { answer, statuses }
}

if (import.meta.main) console.log(await main())
