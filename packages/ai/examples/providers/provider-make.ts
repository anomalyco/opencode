import { AI, Provider } from "@opencode/ai"
import { ChatCompletions } from "@opencode/ai/apis"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region provider-make
  // A provider from plain data, serving the built-in Chat Completions API against any compatible host.
  const local = Provider.make({
    id: "my-openai",
    baseURL: "https://api.openai.com/v1",
    auth: Provider.apiKey("OPENAI_API_KEY"),
    apis: { language: ChatCompletions },
  })
  const model = local().model("gpt-4.1-mini")
  model.api.nativeKeys // the `native` keys the API maps; any other key is sent as written

  // `api.with` copies an API with what one host changes.
  const proxied = Provider.make({
    id: "proxy",
    auth: Provider.apiKey("OPENAI_API_KEY"),
    apis: { language: ChatCompletions.with({ baseURL: "https://api.openai.com/v1" }) },
  })

  const answers = [
    await ai.text({ model, prompt: "Reply with the single word: one." }),
    await ai.text({ model: proxied().model("gpt-4.1-mini"), prompt: "Reply with the single word: two." }),
  ]
  // #endregion
  await ai.dispose()
  return { answers, nativeKeys: model.api.nativeKeys }
}

if (import.meta.main) console.log(await main())
