import { Effect, Schema } from "effect"
import { AI, ai, Message, tool } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region freeform
const calculate = tool({
  name: "calculate",
  description: "Evaluate an arithmetic expression such as 12*7.",
  input: Schema.Struct({ expression: Schema.String }),
  freeform: { type: "regex", pattern: "^[0-9+*/() -]+$" },
})

export const program = ai
  .generate({
    model: openai().model("gpt-5.4-mini"),
    prompt: "What is 12 times 7? Use the calculator.",
    tools: [calculate],
    toolChoice: "required",
    native: { reasoningEffort: "low" },
  })
  .pipe(Effect.map((response) => Message.toolCalls(response.message).map((call) => call.input)))
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
