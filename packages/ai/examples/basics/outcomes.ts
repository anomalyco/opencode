import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region outcomes
  // `generate`, `stream` and `loop` report how the model stopped as data. This answer runs out of tokens.
  const response = await ai.generate({
    model: openai().model("gpt-4.1-mini"),
    prompt: "Write a long poem about the sea.",
    maxTokens: 16,
  })
  if (response.finish.reason === "length") console.log("cut off after", response.usage?.outputTokens, "tokens")
  // #endregion
  await ai.dispose()
  return response.finish
}

if (import.meta.main) console.log(await main())
