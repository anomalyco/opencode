import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region text
  const model = openai().model("gpt-4.1-mini")

  const answer = await ai.text({ model, prompt: "Name the largest planet in one word." })
  // #endregion
  await ai.dispose()
  return answer
}

if (import.meta.main) console.log(await main())
