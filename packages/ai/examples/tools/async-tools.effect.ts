import { Effect, Schema } from "effect"
import { AI, ai, Message, tool } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region async-tools
const base = openai().model("gpt-6-luna")
const model = { ...base, capabilities: { ...base.capabilities, tools: { ...base.capabilities?.tools, async: true } } }

const weather = tool({
  name: "get_weather",
  description: "Look up the weather for a city. Slow: the result arrives later.",
  input: Schema.Struct({ city: Schema.String }),
  async: true,
})
const system = "Start the weather lookup, then answer the rest without waiting. Never invent the weather."
const request = (messages: ReadonlyArray<Message>) =>
  ai.request({ model, system, tools: [weather], messages, native: { reasoningEffort: "low" } })

export const program = Effect.gen(function* () {
  const messages: Array<Message> = [Message.user("Check the weather for Paris. Meanwhile, name one museum there.")]
  const first = yield* ai.generate(request(messages))
  const call = Message.toolCalls(first.message)[0]
  messages.push(
    first.message,
    Message.tool({ id: call.id, name: call.name, result: "Started.", resultType: "text", running: true }),
  )
  const second = yield* ai.generate(request(messages))
  messages.push(
    second.message,
    Message.tool({ id: call.id, name: call.name, result: "22°C and clear", resultType: "text" }),
  )
  return Message.text((yield* ai.generate(request(messages))).message)
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
