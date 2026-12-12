import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region text
const model = openai().model("gpt-4.1-mini")

export const program = ai.text({ model, prompt: "Name the largest planet in one word." })
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
