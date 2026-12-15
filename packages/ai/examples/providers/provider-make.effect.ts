import { Effect } from "effect"
import { AI, ai, Provider } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"

// #region provider-make
const local = Provider.make({
  id: "my-openai",
  baseURL: "https://api.openai.com/v1",
  auth: Provider.apiKey("OPENAI_API_KEY"),
  apis: { language: ChatCompletions },
})
const model = local().model("gpt-4.1-mini")

const proxied = Provider.make({
  id: "proxy",
  auth: Provider.apiKey("OPENAI_API_KEY"),
  apis: { language: ChatCompletions.with({ baseURL: "https://api.openai.com/v1" }) },
})

export const program = Effect.gen(function* () {
  const answers = [
    yield* ai.text({ model, prompt: "Reply with the single word: one." }),
    yield* ai.text({ model: proxied().model("gpt-4.1-mini"), prompt: "Reply with the single word: two." }),
  ]
  return { answers, nativeKeys: model.api.nativeKeys }
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
