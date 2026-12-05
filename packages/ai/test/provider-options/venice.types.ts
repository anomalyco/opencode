import { ai } from "../../src/effect.js"
import { Venice } from "../../src/providers/venice.js"

ai.request({
  model: Venice.model("qwen3-6-27b"),
  prompt: "Hello",
  native: {
    reasoningEffort: "high",
    reasoning: { summary: "concise" },
    veniceParameters: { includeVeniceSystemPrompt: false },
  },
})
ai.request({
  model: Venice.model("future-model", { reasoningEffort: "future-effort" }),
  prompt: "Hello",
  native: {
    reasoning: { enabled: false },
    promptCacheRetention: "future-retention",
    parallelToolCalls: false,
  },
})
ai.request({
  model: Venice.model("qwen3-6-27b"),
  prompt: "Hello",
  // @ts-expect-error Thinking toggles are boolean.
  native: { reasoning: { enabled: "false" } },
})
ai.request({
  model: Venice.model("qwen3-6-27b"),
  prompt: "Hello",
  // @ts-expect-error Venice uses nested reasoning, not Anthropic thinking controls.
  native: { thinking: { type: "disabled" } },
})
ai.request({
  model: Venice.model("qwen3-6-27b"),
  prompt: "Hello",
  // @ts-expect-error Venice's system-prompt toggle is boolean.
  native: { veniceParameters: { includeVeniceSystemPrompt: "false" } },
})
