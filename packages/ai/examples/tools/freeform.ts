import { Schema } from "effect"
import { AI, Message, tool } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region freeform
  // The model writes `expression` as raw text matching the grammar instead of JSON arguments.
  const calculate = tool({
    name: "calculate",
    description: "Evaluate an arithmetic expression such as 12*7.",
    input: Schema.Struct({ expression: Schema.String }),
    freeform: { type: "regex", pattern: "^[0-9+*/() -]+$" },
  })
  const response = await ai.generate({
    model: openai().model("gpt-5.4-mini"),
    prompt: "What is 12 times 7? Use the calculator.",
    tools: [calculate],
    toolChoice: "required",
    native: { reasoningEffort: "low" },
  })
  const calls = Message.toolCalls(response.message) // input is always the { expression } object
  // #endregion
  await ai.dispose()
  return calls.map((call) => call.input)
}

if (import.meta.main) console.log(await main())
