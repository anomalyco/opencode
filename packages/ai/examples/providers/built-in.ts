import { AI, Secret } from "@opencode/ai"
import { anthropic, google, openai } from "@opencode/ai/providers"
import { model as responses } from "@opencode/ai/providers/openai/responses"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region providers
  // A provider is a function from settings to a provider value. Without `apiKey` it reads its environment variables
  // (OPENAI_API_KEY, ANTHROPIC_API_KEY, GEMINI_API_KEY, ...) when each request is sent.
  const provider = openai()
  const gpt = provider.model("gpt-4.1-mini") // the provider's default language API: Responses
  const chat = provider.model("gpt-4.1-mini", { api: "chat-completions" }) // another language API by name
  const claude = anthropic().model("claude-haiku-4-5")
  const gemini = google().model("gemini-2.5-flash")

  // A `Secret` prints as "<redacted>" from String, JSON.stringify and console.log.
  const keyed = openai({ apiKey: Secret.make(process.env.OPENAI_API_KEY ?? "") }).model("gpt-4.1-mini")

  // Each provider's package path exports `model(id, settings)` for hosts that load providers by name.
  const fromPath = responses("gpt-4.1-mini", { headers: { "x-application": "examples" } })

  // A model is a plain record: change it with a spread.
  const short = { ...gpt, options: { ...gpt.options, maxTokens: 20 } }
  // #endregion

  const prompt = "Reply with the single word: ready."
  const answers = []
  for (const model of [short, chat, claude, gemini, keyed, fromPath]) answers.push(await ai.text({ model, prompt }))
  await ai.dispose()
  return { answers, bundled: provider.models.length }
}

if (import.meta.main) console.log(await main())
