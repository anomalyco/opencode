import { Effect } from "effect"
import { AI, ai, Secret } from "@opencode/ai/effect"
import { anthropic, google, openai } from "@opencode/ai/providers"
import { model as responses } from "@opencode/ai/providers/openai/responses"

// #region providers
const provider = openai()
const gpt = provider.model("gpt-4.1-mini")
const chat = provider.model("gpt-4.1-mini", { api: "chat-completions" })
const claude = anthropic().model("claude-haiku-4-5")
const gemini = google().model("gemini-2.5-flash")
const keyed = openai({ apiKey: Secret.make(process.env.OPENAI_API_KEY ?? "") }).model("gpt-4.1-mini")
const fromPath = responses("gpt-4.1-mini", { headers: { "x-application": "examples" } })
const short = { ...gpt, options: { ...gpt.options, maxTokens: 20 } }
// #endregion

const prompt = "Reply with the single word: ready."

export const program = Effect.gen(function* () {
  const answers = yield* Effect.forEach([short, chat, claude, gemini, keyed, fromPath], (model) =>
    ai.text({ model, prompt }),
  )
  return { answers, bundled: provider.models.length }
})

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
