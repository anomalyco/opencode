import { Schema } from "effect"
import { AI, Message, tool } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region loop
  const weather = tool({
    name: "weather",
    description: "Get the current temperature for a city.",
    input: Schema.Struct({ city: Schema.String }),
    output: Schema.Struct({ celsius: Schema.Number }),
    // A plain async function; a throw goes back to the model as an error result.
    execute: async ({ city }) => ({ celsius: city === "Paris" ? 18 : 25 }),
  })

  const events = ai.loop({
    model: openai().model("gpt-4.1-mini"),
    prompt: "Is it warmer in Paris or in Lisbon right now?",
    tools: [weather],
    until: ({ steps }) => steps.length >= 4,
  })
  for await (const event of events) {
    if (event.type === "tool-result") console.log(event.name, event.result)
    if (event.type === "step-finish") console.log("step", event.reason)
  }
  // #endregion

  // #region loop-collect
  const result = await ai.collect(
    ai.loop({ model: openai().model("gpt-4.1-mini"), prompt: "How warm is Paris?", tools: [weather] }),
  )
  result.messages // each step's assistant message and tool results, ready to append to the next request
  // #endregion
  await ai.dispose()
  return Message.text(result.message)
}

if (import.meta.main) console.log(await main())
