import { ai } from "../../src/effect.js"
import { OpenAI } from "../../src/providers/openai.js"

const selected = OpenAI.openai().model("gpt-5")
const chat = OpenAI.openai().model("gpt-4o-mini", { api: "chat-completions" })

ai.request({ model: selected, prompt: "Hello", native: { reasoningEffort: "high" } })
ai.request({ model: selected, prompt: "Hello", native: { reasoningEffort: "experimental" } })
ai.request({ model: selected, prompt: "Hello", native: { textVerbosity: "low" } })
ai.request({ model: selected, prompt: "Hello", native: { textVerbosity: "verbose" } })
ai.request({ model: selected, prompt: "Hello", native: { serviceTier: "scale" } })
ai.request({ model: selected, prompt: "Hello", native: { serviceTier: "ultrafast" } })
ai.request({ model: selected, prompt: "Hello", native: { serviceTier: "future-tier" } })
ai.request({ model: chat, prompt: "Hello", native: { reasoningEffort: "max" } })
ai.request({ model: chat, prompt: "Hello", native: { reasoningEffort: "experimental" } })

ai.request({
  model: selected,
  prompt: "Hello",
  // @ts-expect-error OpenAI reasoning effort must be a string.
  native: { reasoningEffort: 1 },
})
