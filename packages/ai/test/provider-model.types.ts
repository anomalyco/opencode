import {
  Anthropic,
  Google,
  Groq,
  OpenAI,
  OpenAICompatible,
  OpenCode,
  OpenRouter,
  VercelAIGateway,
  XAI,
} from "../src/providers/index.js"

OpenAI.model("gpt-5")
OpenAI.openai().model("gpt-5", { api: "chat-completions" })
OpenAI.openai().model("gpt-image-1", { api: "openai-images" })
Anthropic.model("claude-sonnet-4-6")
Google.model("gemini-2.5-flash")
Groq.model("llama-3.3-70b-versatile")
OpenRouter.openrouter().model("openai/gpt-5", { api: "system-one" })
XAI.model("grok-4")
OpenCode.opencode().model("decision", { api: "system-one" })

OpenAI.model("gpt-5", { apiKey: "key" })
Anthropic.model("claude-sonnet-4-6", { apiKey: "key" })

// @ts-expect-error OpenAI-compatible models still require a base URL.
OpenAICompatible.model("model")

const groqConfig: Groq.Settings = { apiKey: "key" }
const xaiConfig: XAI.Settings = { apiKey: "key" }
const gatewayConfig: VercelAIGateway.Settings = { apiKey: "key" }
const compatibleConfig: OpenAICompatible.Settings = { baseURL: "https://example.com/v1" }

Groq.groq(groqConfig)
XAI.xai(xaiConfig)
VercelAIGateway.vercelAIGateway(gatewayConfig)
OpenAICompatible.openaiCompatible(compatibleConfig)
