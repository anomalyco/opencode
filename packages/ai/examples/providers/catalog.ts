import { Provider } from "@opencode/ai"
import {
  ChatCompletions,
  CohereChat,
  Converse,
  Gemini,
  Interactions,
  Messages,
  MistralChat,
  OpenAIEmbeddings,
  OpenAIImages,
  Responses,
  SystemOne,
} from "@opencode/ai/apis"
import {
  alibaba,
  amazonBedrock,
  anthropicCompatible,
  azure,
  baseten,
  byteplus,
  cartesia,
  cerebras,
  cloudflareAIGateway,
  cloudflareWorkersAI,
  cohere,
  deepgram,
  deepinfra,
  deepseek,
  digitalocean,
  elevenlabs,
  fireworks,
  googleVertex,
  groq,
  meta,
  minimax,
  mistral,
  moonshot,
  openaiCompatible,
  openaiCompatibleResponses,
  opencode,
  openrouter,
  togetherai,
  typesafeAI,
  venice,
  vercelAIGateway,
  volcengine,
  zai,
  zaiCodingPlan,
} from "@opencode/ai/providers"

export async function main() {
  // #region catalog
  // Every built-in provider. Building a model sends nothing; URL settings (region, resource, account) are read now.
  const models = [
    alibaba({ region: "ap-southeast-1" }).model("qwen3-max"),
    amazonBedrock({ region: "us-east-1" }).model("anthropic.claude-haiku-4-5"),
    anthropicCompatible({ baseURL: "https://anthropic.example.com/v1" }).model("claude-haiku-4-5"),
    azure({ resourceName: "my-resource" }).model("gpt-4.1-mini"),
    baseten().decision("decision-models/baseten-elephant-9b-latest"),
    byteplus().video("seedance-1-0-pro"),
    cartesia().speech("sonic-3"),
    cerebras().model("llama-3.3-70b"),
    cloudflareAIGateway({ accountId: "account", gatewayId: "default" }).model(
      "workers-ai/@cf/meta/llama-3.1-8b-instruct",
    ),
    cloudflareWorkersAI({ accountId: "account" }).model("@cf/meta/llama-3.1-8b-instruct"),
    cohere().embedding("embed-v4.0"),
    deepgram().transcription("nova-3"),
    deepinfra().model("meta-llama/Llama-3.3-70B-Instruct"),
    deepseek().model("deepseek-chat"),
    digitalocean().model("llama3.3-70b-instruct"),
    elevenlabs().speech("eleven_flash_v2_5"),
    fireworks().model("accounts/fireworks/models/llama-v3p3-70b-instruct"),
    googleVertex({ project: "my-project", location: "global" }).model("gemini-3.5-flash"),
    groq().model("llama-3.3-70b-versatile"),
    meta().model("llama-5"),
    minimax().model("MiniMax-M3"),
    mistral().model("mistral-small-latest"),
    moonshot().model("kimi-k3"),
    openaiCompatible({ provider: "local", baseURL: "http://localhost:8080/v1", apiKey: false }).model("llama-3.3-70b"),
    openaiCompatibleResponses({ provider: "local", baseURL: "http://localhost:8080/v1", apiKey: false }).model(
      "gpt-oss-120b",
    ),
    opencode().model("claude-opus-5-5"),
    openrouter().model("openai/gpt-4.1-mini"),
    togetherai().model("meta-llama/Llama-3.3-70B-Instruct-Turbo"),
    typesafeAI().decision("jev-latest"),
    venice().model("venice-uncensored"),
    vercelAIGateway().model("openai/gpt-4.1-mini"),
    volcengine().video("doubao-seedance-1-0-pro"),
    zai().model("glm-5"),
    zaiCodingPlan().model("glm-5"),
  ]

  // The built-in wire APIs, to serve from a provider of your own. The first API of each kind is that kind's default.
  const host = Provider.make({
    id: "my-host",
    baseURL: "https://llm.example.com/v1",
    auth: Provider.apiKey("MY_HOST_API_KEY"),
    apis: {
      language: [Responses, ChatCompletions, Messages, Gemini, Interactions, Converse, CohereChat, MistralChat],
      image: OpenAIImages,
      embedding: OpenAIEmbeddings,
      decision: SystemOne,
    },
  })
  const served = [
    host().model("default"),
    host().model("claude", { api: "messages" }),
    host().image("image-1"),
    host().embedding("embed-1"),
    host().decision("decide-1"),
  ]
  // #endregion
  return [...models, ...served].map((model) => `${model.provider}/${model.id} ${model.kind} ${model.api.name}`)
}

if (import.meta.main) console.log(await main())
