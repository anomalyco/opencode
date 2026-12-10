import { ai } from "../../src/effect.js"
import { XAI } from "../../src/providers/xai.js"

const model = XAI.model("grok-4")

ai.request({ model, prompt: "Hello", native: { reasoningEffort: "high" } })
ai.request({ model, prompt: "Hello", native: { reasoningEffort: "experimental" } })

ai.request({
  model,
  prompt: "Hello",
  // @ts-expect-error xAI's OpenAI-compatible reasoning effort must be a string.
  native: { reasoningEffort: true },
})
