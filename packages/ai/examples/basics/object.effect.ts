import { Effect, Schema } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

const model = openai().model("gpt-4.1-mini")

// #region object
const City = Schema.Struct({ city: Schema.String, country: Schema.String })

export const program = Effect.gen(function* () {
  const city = yield* ai.object({ model, prompt: "Pick a European capital.", schema: City })
  const response = yield* ai.generate({ model, prompt: "Pick an Asian capital.", schema: City })
  return { city, other: response.object }
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
