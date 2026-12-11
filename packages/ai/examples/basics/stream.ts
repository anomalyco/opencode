import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region stream
  // `ai.request` builds a plain, provider-neutral request you can keep, edit with a spread and send again.
  const request = ai.request({ model: openai().model("gpt-4.1-mini"), prompt: "Count from 1 to 5.", temperature: 0 })

  let text = ""
  for await (const event of ai.stream(request)) {
    if (event.type === "text-delta") text += event.text
    if (event.type === "finish") console.log(event.reason, event.usage?.totalTokens)
  }
  // #endregion

  // #region collect
  // `collect` folds the events of `stream` or `loop` into one result instead.
  const result = await ai.collect(ai.stream(request))
  result.message // the final assistant message
  result.steps // one { message, usage?, finish } per model call
  // #endregion
  await ai.dispose()
  return { text, collected: result.finish.reason }
}

if (import.meta.main) console.log(await main())
