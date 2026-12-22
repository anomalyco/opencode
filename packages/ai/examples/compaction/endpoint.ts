import { AI, Message } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region endpoint
  const request = ai.request({
    model: openai().model("gpt-5.4-mini"),
    messages: [
      Message.user("My name is Ada and I am planning a trip to Lisbon in May."),
      Message.assistant("Great choice! Lisbon in May is warm and sunny."),
      Message.user("I like seafood and old trams."),
    ],
    native: { reasoningEffort: "low" },
  })

  // One call to /responses/compact. `replacement` replaces the whole input window; don't append it.
  if (!ai.canCompact(request)) throw new Error("This model's API has no compact endpoint")
  const compacted = await ai.compact(request)
  const next = { ...request, messages: [...compacted.replacement, Message.user("What is my name?")] }
  const answer = Message.text((await ai.generate(next)).message)
  // #endregion
  return { kept: compacted.replacement.length, answer }
}

if (import.meta.main) console.log(await main())
