import { AI, Message } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region checkpoint
  const messages = [
    Message.user("My name is Ada and I am planning a trip to Lisbon in May."),
    Message.assistant("Great choice! Lisbon in May is warm and sunny."),
    Message.user("I like seafood and old trams."),
  ]
  const request = ai.request({ model: openai().model("gpt-5.4-mini"), messages, native: { reasoningEffort: "low" } })

  // A streamed checkpoint: one encrypted CompactionPart, not a replacement window. You choose what history to keep.
  const result = await ai.compact(request, { mechanism: "trigger" })
  const next = {
    ...request,
    messages: [Message.assistant([result.checkpoint]), messages[2], Message.user("What is my name?")],
  }
  const answer = Message.text((await ai.generate(next)).message)
  // #endregion
  return { responseID: result.responseID, answer }
}

if (import.meta.main) console.log(await main())
