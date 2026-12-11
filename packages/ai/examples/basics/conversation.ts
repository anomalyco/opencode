import { AI, Message } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region conversation
  const model = openai().model("gpt-4.1-mini")
  const first = ai.request({
    model,
    system: "Answer in one word.",
    messages: [Message.user("My favorite color is teal. Remember it.")],
    temperature: 0,
  })
  const reply = await ai.generate(first)

  // A request is plain data: spread it to add the reply and the next turn.
  const second = { ...first, messages: [...first.messages, reply.message, Message.user("What is my favorite color?")] }
  const answer = await ai.text(second)
  // #endregion
  await ai.dispose()
  return answer
}

if (import.meta.main) console.log(await main())
