import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region timeouts
  // In the Promise API every time is in milliseconds.
  const base = openai().model("gpt-4.1-mini")
  // A model default: no more than 10 seconds to the response headers.
  const model = { ...base, options: { ...base.options, http: { timeout: { headers: 10_000 } } } }

  // A request's own limit: the whole call, or per phase. `false` turns a limit off.
  const quick = await ai.text({ model, prompt: "Say one.", http: { timeout: 30_000 } })
  const phased = await ai.text({
    model,
    prompt: "Say two.",
    http: { timeout: { total: 60_000, headers: 15_000, chunk: 5_000 } },
  })
  // #endregion
  await ai.dispose()
  return [quick, phased]
}

if (import.meta.main) console.log(await main())
