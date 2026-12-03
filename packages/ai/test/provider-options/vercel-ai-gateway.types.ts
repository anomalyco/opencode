import { ai } from "../../src/effect.js"
import { VercelAIGateway } from "../../src/providers/vercel-ai-gateway.js"

const gateway = VercelAIGateway.vercelAIGateway({
  apiKey: "fixture",
  gateway: { only: ["anthropic", "bedrock"], caching: "auto" },
  reasoningEffort: "high",
})
ai.request({
  model: gateway.model("meta/muse-spark-1.3", { api: "chat-completions" }),
  prompt: "Hello",
  providerOptions: { reasoningEffort: "max" },
})
ai.request({
  model: gateway.model("anthropic/claude-sonnet-5.5", { api: "messages" }),
  prompt: "Hello",
  providerOptions: { thinking: { type: "enabled", budgetTokens: 2048 } },
})
ai.request({
  model: gateway.model("openai/gpt-6-luna", { api: "responses" }),
  prompt: "Hello",
  providerOptions: { reasoningSummary: "detailed", cacheTTL: "1h" },
})
VercelAIGateway.vercelAIGateway({
  gateway: { byok: { anthropic: [{ apiKey: "fixture" }] } },
  upstream: { google: { thinkingConfig: { includeThoughts: true, thinkingBudget: 1024 } } },
})
// @ts-expect-error A thinking budget is numeric.
VercelAIGateway.model("anthropic/claude-sonnet-4-6", { thinking: { type: "enabled", budgetTokens: "many" } })
