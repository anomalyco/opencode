import { Schema } from "effect"
import { AI, Message, tool } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region async-tools
  // The bundled catalog doesn't mark GPT-6 as taking async tools yet, so set the capability with a spread.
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

  const messages: Array<Message> = [Message.user("Check the weather for Paris. Meanwhile, name one museum there.")]
  const first = await ai.generate(request(messages))
  const call = Message.toolCalls(first.message)[0]
  // Answer that the call is still running; the model keeps working.
  messages.push(
    first.message,
    Message.tool({ id: call.id, name: call.name, result: "Started.", resultType: "text", running: true }),
  )
  const second = await ai.generate(request(messages))

  // The final result goes out later under the same call ID.
  messages.push(
    second.message,
    Message.tool({ id: call.id, name: call.name, result: "22°C and clear", resultType: "text" }),
  )
  const answer = Message.text((await ai.generate(request(messages))).message)
  // #endregion
  return answer
}

if (import.meta.main) console.log(await main())
