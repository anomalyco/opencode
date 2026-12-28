import { ai } from "../../src/effect.js"
import { Mistral } from "../../src/providers/mistral.js"

const selected = Mistral.mistral().model("mistral-small-latest")

ai.request({ model: selected, prompt: "Hello", native: { reasoningEffort: "high" } })
ai.request({ model: selected, prompt: "Hello", native: { reasoningEffort: "future-effort" } })
ai.request({ model: selected, prompt: "Hello", native: { promptMode: "reasoning" } })
ai.request({ model: selected, prompt: "Hello", native: { parallelToolCalls: false } })
ai.request({ model: selected, prompt: "Hello", native: { promptCacheKey: "session-1" } })

ai.request({
  model: selected,
  prompt: "Hello",
  // @ts-expect-error Mistral reasoning effort must be a string.
  native: { reasoningEffort: 1 },
})

ai.request({
  model: selected,
  prompt: "Hello",
  // @ts-expect-error Mistral prompt mode only supports reasoning.
  native: { promptMode: "standard" },
})
