import { ai } from "../../src/effect.js"
import { OpenAICompatible } from "../../src/providers/openai-compatible.js"

const model = OpenAICompatible.openaiCompatible({ baseURL: "https://example.com" }).model("model", {
  api: "responses",
})

ai.request({ model, prompt: "Hello", native: { reasoningSummary: "detailed" } })
ai.request({ model, prompt: "Hello", native: { reasoningEffort: "high" } })
ai.request({ model, prompt: "Hello", native: { reasoningEffort: "experimental" } })
ai.request({ model, prompt: "Hello", native: { textVerbosity: "low" } })
ai.request({ model, prompt: "Hello", native: { textVerbosity: "verbose" } })

ai.request({
  model,
  prompt: "Hello",
  // @ts-expect-error Open Responses reasoning summaries use a fixed union.
  native: { reasoningSummary: "full" },
})
