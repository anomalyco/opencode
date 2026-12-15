import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region timeouts
// A request from the Effect API takes a Duration input. Model and route options stay in milliseconds, since both
// entry points share them.
const base = openai().model("gpt-4.1-mini")
const model = { ...base, options: { ...base.options, http: { timeout: { headers: 10_000 } } } }

export const program = Effect.all([
  ai.text({ model, prompt: "Say one.", http: { timeout: "30 seconds" } }),
  ai.text({
    model,
    prompt: "Say two.",
    http: { timeout: { total: "1 minute", headers: "15 seconds", chunk: "5 seconds" } },
  }),
])
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
