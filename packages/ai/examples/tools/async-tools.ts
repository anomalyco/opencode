import { Schema } from "effect"
import { AI, Message, tool, type AssistantMessage, type ToolMessage, type UserMessage } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region async-tools
  // GPT-6 takes async tools: a call can answer later while the model keeps working.

  const model = openai().model("gpt-6-luna")

  const weather = tool({
    name: "get_weather",
    description: "Look up the weather for a city. Slow: the result arrives later.",
    input: Schema.Struct({ city: Schema.String }),
    async: true,
  })
  const system = "Start the weather lookup, then answer the rest without waiting. Never invent the weather."
  const request = (messages: ReadonlyArray<UserMessage | AssistantMessage | ToolMessage>) =>
    ai.request({ model, system, tools: [weather], messages, native: { reasoningEffort: "low" } })

  const messages: Array<UserMessage | AssistantMessage | ToolMessage> = [
    Message.user("Check the weather for Paris. Meanwhile, name one museum there."),
  ]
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
