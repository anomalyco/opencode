import { ai } from "../../src/effect.js"
import { AnthropicCompatible } from "../../src/providers/anthropic-compatible.js"

const model = AnthropicCompatible.anthropicCompatible({ baseURL: "https://example.com" }).model("claude")

ai.request({ model, prompt: "Hello", providerOptions: { effort: "high" } })

ai.request({
  model,
  prompt: "Hello",
  // @ts-expect-error Anthropic effort must be a string.
  providerOptions: { effort: 1 },
})
