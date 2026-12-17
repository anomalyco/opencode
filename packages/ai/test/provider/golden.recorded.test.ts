import * as Anthropic from "../../src/providers/anthropic.js"
import * as AnthropicCompatible from "../../src/providers/anthropic-compatible.js"
import { Cerebras } from "../../src/providers/cerebras.js"
import { CloudflareAIGateway } from "../../src/providers/cloudflare-ai-gateway.js"
import { CloudflareWorkersAI } from "../../src/providers/cloudflare-workers-ai.js"
import { DeepInfra } from "../../src/providers/deepinfra.js"
import { TogetherAI } from "../../src/providers/togetherai.js"
import * as Google from "../../src/providers/google.js"
import * as OpenAI from "../../src/providers/openai.js"
import { describeRecordedGoldenScenarios } from "../recorded-golden.js"

const openAI = OpenAI.openai({
  apiKey: process.env.OPENAI_API_KEY ?? "fixture",
})
const openAIResponses = openAI.model("gpt-5.5")
const anthropic = Anthropic.anthropic({
  apiKey: process.env.ANTHROPIC_API_KEY ?? "fixture",
})
const anthropicOpus = anthropic.model("claude-opus-4-7")
const minimax = AnthropicCompatible.anthropicCompatible({
  apiKey: process.env.MINIMAX_API_KEY ?? "fixture",
  baseURL: "https://api.minimax.io/anthropic/v1",
  provider: "minimax",
}).model("MiniMax-M3")
const google = Google.google({ apiKey: process.env.GOOGLE_GENERATIVE_AI_API_KEY ?? "fixture" })
const gemini = google.model("gemini-2.5-flash")
const cloudflareAIGatewaySettings = {
  accountId: process.env.CLOUDFLARE_ACCOUNT_ID ?? "fixture-account",
  gatewayId:
    process.env.CLOUDFLARE_GATEWAY_ID && process.env.CLOUDFLARE_GATEWAY_ID !== process.env.CLOUDFLARE_ACCOUNT_ID
      ? process.env.CLOUDFLARE_GATEWAY_ID
      : undefined,
  gatewayApiKey: process.env.CLOUDFLARE_API_TOKEN ?? "fixture",
}
const cloudflareWorkers = CloudflareWorkersAI.cloudflareWorkersAI({
  accountId: process.env.CLOUDFLARE_ACCOUNT_ID ?? "fixture-account",
  apiKey: process.env.CLOUDFLARE_API_KEY ?? "fixture",
})
const cloudflareAIGatewayWorkers = CloudflareAIGateway.model(
  "workers-ai/@cf/meta/llama-3.1-8b-instruct",
  cloudflareAIGatewaySettings,
)
const cloudflareAIGatewayWorkersTools = CloudflareAIGateway.model(
  "workers-ai/@cf/openai/gpt-oss-20b",
  cloudflareAIGatewaySettings,
)
const cloudflareAIGatewayClaude = CloudflareAIGateway.model("anthropic/claude-haiku-4.5", cloudflareAIGatewaySettings)
const cloudflareAIGatewayOpenAI = CloudflareAIGateway.model("openai/gpt-5-nano", cloudflareAIGatewaySettings)
const cloudflareWorkersAI = cloudflareWorkers.model("@cf/meta/llama-3.1-8b-instruct")
const cloudflareWorkersAITools = cloudflareWorkers.model("@cf/openai/gpt-oss-20b")
const together = TogetherAI.togetherai({
  apiKey: process.env.TOGETHER_API_KEY ?? process.env.TOGETHER_AI_API_KEY ?? "fixture",
}).model("meta-llama/Llama-3.3-70B-Instruct-Turbo")
const cerebras = Cerebras.cerebras({ apiKey: process.env.CEREBRAS_API_KEY ?? "fixture" }).model("gpt-oss-120b")
const deepInfra = DeepInfra.deepinfra({ apiKey: process.env.DEEPINFRA_API_KEY ?? "fixture" }).model(
  "meta-llama/Llama-3.3-70B-Instruct-Turbo",
)

const redactCloudflareURL = (url: string) =>
  url
    .replace(/\/client\/v4\/accounts\/[^/]+\/ai\/v1\//, "/client/v4/accounts/{account}/ai/v1/")
    .replace(/\/v1\/[^/]+\/[^/]+\/(anthropic|openai)\//, "/v1/{account}/{gateway}/$1/")

const cloudflareOptions = {
  redact: { url: redactCloudflareURL },
}

describeRecordedGoldenScenarios([
  {
    name: "OpenAI Responses gpt-5.5",
    prefix: "openai-responses",
    model: openAIResponses,
    requires: ["OPENAI_API_KEY"],
    tags: ["flagship"],
    scenarios: [
      { id: "reasoning", temperature: false },
      { id: "reasoning-continuation", temperature: false },
      { id: "tool-loop", temperature: false },
      { id: "image-tool-result", temperature: false, maxTokens: 40 },
    ],
  },
  {
    name: "Anthropic Opus 4.7",
    prefix: "anthropic-messages",
    model: anthropicOpus,
    requires: ["ANTHROPIC_API_KEY"],
    tags: ["flagship"],
    options: { redact: { allowRequestHeaders: ["anthropic-version"] } },
    scenarios: [{ id: "image-tool-result", temperature: false, maxTokens: 40 }],
  },
  {
    name: "MiniMax M3 Anthropic-compatible",
    prefix: "anthropic-compatible-messages",
    protocol: "anthropic-messages",
    model: minimax,
    requires: ["MINIMAX_API_KEY"],
    options: { redact: { allowRequestHeaders: ["anthropic-version"] } },
    scenarios: ["text", "tool-call", "tool-loop"],
  },
  {
    name: "Gemini 2.5 Flash",
    prefix: "gemini",
    model: gemini,
    requires: ["GOOGLE_GENERATIVE_AI_API_KEY"],
    scenarios: [{ id: "image", maxTokens: 160 }],
  },
  {
    name: "Cloudflare AI Gateway Workers AI Llama 3.1 8B",
    prefix: "cloudflare-ai-gateway",
    model: cloudflareAIGatewayWorkers,
    requires: ["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_API_TOKEN"],
    options: cloudflareOptions,
    scenarios: ["text"],
  },
  {
    name: "Cloudflare AI Gateway Workers AI GPT OSS 20B Tools",
    prefix: "cloudflare-ai-gateway",
    model: cloudflareAIGatewayWorkersTools,
    requires: ["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_API_TOKEN"],
    options: cloudflareOptions,
    scenarios: [{ id: "tool-call", maxTokens: 120 }],
  },
  {
    name: "Cloudflare AI Gateway Claude Haiku 4.5",
    prefix: "cloudflare-ai-gateway",
    model: cloudflareAIGatewayClaude,
    requires: ["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_API_TOKEN"],
    options: { redact: { url: redactCloudflareURL, allowRequestHeaders: ["anthropic-version"] } },
    scenarios: ["text", "tool-loop"],
  },
  {
    name: "Cloudflare AI Gateway OpenAI GPT-5 Nano",
    prefix: "cloudflare-ai-gateway",
    model: cloudflareAIGatewayOpenAI,
    requires: ["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_API_TOKEN"],
    options: cloudflareOptions,
    scenarios: [
      { id: "text", temperature: false, maxTokens: 2000 },
      { id: "tool-loop", temperature: false, maxTokens: 2000, timeout: 30_000 },
    ],
  },
  {
    name: "Cloudflare Workers AI Llama 3.1 8B",
    prefix: "cloudflare-workers-ai",
    model: cloudflareWorkersAI,
    requires: ["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_API_KEY"],
    options: cloudflareOptions,
    scenarios: ["text"],
  },
  {
    name: "Cloudflare Workers AI GPT OSS 20B Tools",
    prefix: "cloudflare-workers-ai",
    model: cloudflareWorkersAITools,
    requires: ["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_API_KEY"],
    options: cloudflareOptions,
    scenarios: [{ id: "tool-call", maxTokens: 120 }],
  },
  {
    name: "TogetherAI Llama 3.3 70B",
    prefix: "openai-compatible-chat",
    model: together,
    requires: ["TOGETHER_API_KEY"],
    scenarios: [
      {
        id: "text",
        cassette: "openai-compatible-chat/togetherai-streams-text",
        prompt: "Reply with exactly: Hello!",
        maxTokens: 20,
      },
      { id: "tool-call", cassette: "openai-compatible-chat/togetherai-streams-tool-call" },
    ],
  },
  {
    name: "Cerebras GPT OSS 120B",
    prefix: "cerebras-chat",
    model: cerebras,
    requires: ["CEREBRAS_API_KEY"],
    scenarios: [
      { id: "text", maxTokens: 256, temperature: false },
      { id: "tool-call", maxTokens: 512, temperature: false },
      { id: "tool-loop", maxTokens: 512, temperature: false, timeout: 30_000 },
    ],
  },
  {
    name: "DeepInfra Llama 3.3 70B",
    prefix: "deepinfra-chat",
    model: deepInfra,
    requires: ["DEEPINFRA_API_KEY"],
    scenarios: ["text", "tool-call", { id: "tool-loop", timeout: 30_000 }],
  },
])
