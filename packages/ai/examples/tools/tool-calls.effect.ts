import { Effect, Schema } from "effect"
import { AI, ai, Message, tool } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region tool-calls
const lookup = tool({
  name: "lookup_order",
  description: "Look up an order's status by ID.",
  input: Schema.Struct({ id: Schema.String }),
})
const model = openai().model("gpt-4.1-mini")
const messages = [Message.user("Where is order A-17?")]

export const program = Effect.gen(function* () {
  const first = yield* ai.generate({
    model,
    messages,
    tools: [lookup],
    toolChoice: { type: "tool", name: "lookup_order" },
  })
  const results = Message.toolCalls(first.message).map((call) =>
    Message.tool({ id: call.id, name: call.name, result: { status: "shipped" } }),
  )
  const second = yield* ai.generate({ model, messages: [...messages, first.message, ...results], tools: [lookup] })
  return Message.text(second.message)
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
