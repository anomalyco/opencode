import { Schema } from "effect"
import { AI, Message, tool } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region tool-calls
  // A tool without `execute` is only described to the model; you run its calls yourself.
  const lookup = tool({
    name: "lookup_order",
    description: "Look up an order's status by ID.",
    input: Schema.Struct({ id: Schema.String }),
  })
  const model = openai().model("gpt-4.1-mini")
  const messages = [Message.user("Where is order A-17?")]

  // Force the tool on the first call.
  const first = await ai.generate({
    model,
    messages,
    tools: [lookup],
    toolChoice: { type: "tool", name: "lookup_order" },
  })
  const results = Message.toolCalls(first.message).map((call) =>
    Message.tool({ id: call.id, name: call.name, result: { status: "shipped" } }),
  )

  // `text` takes no tools, so the follow-up that still declares them is a `generate`.
  const second = await ai.generate({ model, messages: [...messages, first.message, ...results], tools: [lookup] })
  const answer = Message.text(second.message)
  // #endregion
  await ai.dispose()
  return answer
}

if (import.meta.main) console.log(await main())
