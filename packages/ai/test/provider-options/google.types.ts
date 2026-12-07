import { ai } from "../../src/effect.js"
import { Google } from "../../src/providers/google.js"

const model = Google.model("gemini-2.5-pro")

ai.request({
  model,
  prompt: "Hello",
  native: { thinkingConfig: { thinkingBudget: 1024 } },
})

ai.request({
  model,
  prompt: "Hello",
  native: {
    // @ts-expect-error Gemini safety settings require a threshold for every category.
    safetySettings: [{ category: "HARM_CATEGORY_HATE_SPEECH" }],
  },
})

ai.request({
  model,
  prompt: "Hello",
  native: {
    cachedContent: "cachedContents/example",
    safetySettings: [{ category: "HARM_CATEGORY_HATE_SPEECH", threshold: "BLOCK_ONLY_HIGH" }],
    serviceTier: "future-tier",
    thinkingConfig: { thinkingLevel: "high", includeThoughts: true },
  },
})

ai.request({
  model,
  prompt: "Hello",
  // @ts-expect-error Gemini thinking budgets must be numeric.
  native: { thinkingConfig: { thinkingBudget: "large" } },
})

ai.request({
  model,
  prompt: "Hello",
  native: { thinkingConfig: { thinkingLevel: "maximum" } },
})
