// #region docs
import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"
// #endregion

// #region text
const model = openai().model("gpt-4.1-mini")

export const program = ai.text({ model, prompt: "Name the largest planet in one word." })
// #endregion

export async function docsExample() {
  // #region docs
  const model = openai().model("gpt-4.1-mini")
  const program = ai.text({
    model,
    prompt: "Name the largest planet in one word.",
  })

  const answer = await Effect.runPromise(
    program.pipe(Effect.provide(AI.layerFetch)),
  )
  console.log(answer)
  // #endregion
}

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))