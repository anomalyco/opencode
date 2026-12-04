import { ai } from "../../src/effect.js"
import { Groq } from "../../src/providers/groq.js"

const model = Groq.groq().model("openai/gpt-oss-120b")

ai.request({
  model,
  prompt: "Hello",
  providerOptions: {
    includeReasoning: true,
    reasoningEffort: "low",
    parallelToolCalls: false,
    serviceTier: "performance",
    user: "user",
  },
})
ai.request({ model, prompt: "Hello", providerOptions: { serviceTier: "future-tier" } })

// @ts-expect-error includeReasoning is a boolean.
ai.request({ model, prompt: "Hello", providerOptions: { includeReasoning: "yes" } })
// @ts-expect-error user is a string.
ai.request({ model, prompt: "Hello", providerOptions: { user: 1 } })
// @ts-expect-error parallelToolCalls is a boolean.
ai.request({ model, prompt: "Hello", providerOptions: { parallelToolCalls: "no" } })
