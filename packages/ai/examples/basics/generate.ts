import { AI, Message } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region generate
  const response = await ai.generate({
    model: openai().model("gpt-4.1-mini"),
    system: "You are concise.",
    prompt: "Say hello in one short sentence.",
    maxTokens: 40,
    temperature: 0,
  })

  const text = Message.text(response.message) // also Message.reasoning and Message.toolCalls
  const tokens = response.usage?.totalTokens
  const reason = response.finish.reason // "stop", "length", "tool-calls", "content-filter", "error" or "unknown"
  // #endregion
  await ai.dispose()
  return { text, tokens, reason }
}

if (import.meta.main) console.log(await main())
