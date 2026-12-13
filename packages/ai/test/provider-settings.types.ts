import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { Provider } from "../src/provider.js"
import { Alibaba } from "../src/providers/alibaba.js"
import { AmazonBedrock } from "../src/providers/amazon-bedrock.js"
import { Anthropic } from "../src/providers/anthropic.js"
import { AnthropicCompatible } from "../src/providers/anthropic-compatible.js"
import { AssemblyAI } from "../src/providers/assemblyai.js"
import { Azure } from "../src/providers/azure.js"
import { Baseten } from "../src/providers/baseten.js"
import { BytePlus } from "../src/providers/byteplus.js"
import { Cartesia } from "../src/providers/cartesia.js"
import { Cerebras } from "../src/providers/cerebras.js"
import { CloudflareAIGateway } from "../src/providers/cloudflare-ai-gateway.js"
import { CloudflareWorkersAI } from "../src/providers/cloudflare-workers-ai.js"
import { Cohere } from "../src/providers/cohere.js"
import { Deepgram } from "../src/providers/deepgram.js"
import { DeepInfra } from "../src/providers/deepinfra.js"
import { DeepSeek } from "../src/providers/deepseek.js"
import { DigitalOcean } from "../src/providers/digitalocean.js"
import { ElevenLabs } from "../src/providers/elevenlabs.js"
import { Fireworks } from "../src/providers/fireworks.js"
import { Google } from "../src/providers/google.js"
import { GoogleVertex } from "../src/providers/google-vertex.js"
import { model as googleVertexMessages } from "../src/providers/google-vertex/messages.js"
import { Groq } from "../src/providers/groq.js"
import { Meta } from "../src/providers/meta.js"
import { MiniMax } from "../src/providers/minimax.js"
import { Mistral } from "../src/providers/mistral.js"
import { Moonshot } from "../src/providers/moonshot.js"
import { OpenAI } from "../src/providers/openai.js"
import { OpenAICompatible } from "../src/providers/openai-compatible.js"
import { OpenCode } from "../src/providers/opencode.js"
import { OpenRouter } from "../src/providers/openrouter.js"
import { TogetherAI } from "../src/providers/togetherai.js"
import { TypeSafeAI } from "../src/providers/typesafe-ai.js"
import { Venice } from "../src/providers/venice.js"
import { VercelAIGateway } from "../src/providers/vercel-ai-gateway.js"
import { Volcengine } from "../src/providers/volcengine.js"
import { XAI } from "../src/providers/xai.js"
import { ZAI } from "../src/providers/zai.js"
import { ZAICodingPlan } from "../src/providers/zai-coding-plan.js"
import { Secret } from "../src/secret.js"

type Equal<A, B> = [A, B] extends [B, A] ? true : false
type Assert<T extends true> = T

const local = Provider.make({
  id: "local",
  baseURL: "http://localhost:8080/v1",
  auth: Provider.apiKey("LOCAL_API_KEY"),
  apis: { language: OpenAIChat.api },
})

// A provider's settings are its connection settings, its default API's declared options and its own settings.
Groq.groq({ apiKey: "key", baseURL: "https://proxy.test/v1", includeReasoning: true, user: "u" })
AmazonBedrock.amazonBedrock({ region: "us-west-2", profile: "dev", thinking: { type: "adaptive" } })
Azure.azure({ resourceName: "resource", apiVersion: "v1", reasoningEffort: "high" })
OpenAI.openai({ organization: "org", reasoningEffort: "high" })
Anthropic.anthropic({ authToken: "token", effort: "high" })
Anthropic.anthropic({ authToken: Secret.make("token") })
AnthropicCompatible.anthropicCompatible({ baseURL: "https://example.test/v1", authToken: Secret.make("token") })
AmazonBedrock.amazonBedrock({ apiKey: Secret.make("key"), region: "us-east-1" })
GoogleVertex.googleVertex({ accessToken: Secret.make("token"), project: "p", location: "us-central1" })
googleVertexMessages("claude-sonnet-4-6", { accessToken: Secret.make("token"), project: "p", location: "us-central1" })

// Options a provider doesn't declare go in `native`.
Groq.groq({ native: { custom: true } })
local({ native: { temperature: 1 } })

// @ts-expect-error `baseURL` is the setting's name.
Groq.groq({ baseUrl: "https://proxy.test/v1" })
// @ts-expect-error `apiKey` is the setting's name.
OpenAI.openai({ api_key: "sk-test" })
// @ts-expect-error a misspelled own setting is a type error.
AmazonBedrock.amazonBedrock({ regoin: "us-west-2" })
// @ts-expect-error an index signature on the API's options doesn't open the settings.
Anthropic.anthropic({ custom: true })
// @ts-expect-error a provider made from data takes only the keys it declares.
local({ temperature: 1 })
// @ts-expect-error declared options keep their types.
Groq.groq({ includeReasoning: "yes" })
// @ts-expect-error Azure needs `resourceName` or `baseURL`.
Azure.azure({ apiKey: "key" })

// Package paths take settings as config files write them: any other key is sent as a provider option.
Groq.model("openai/gpt-oss-120b", { includeReasoning: true, custom: { nested: true } })
AmazonBedrock.model("anthropic.claude-sonnet-4-5", { region: "us-east-1", custom: true })
OpenAI.model("gpt-5.4", { api_key: "still a provider option here" })
// @ts-expect-error declared keys keep their types at package paths too.
Groq.model("openai/gpt-oss-120b", { includeReasoning: "yes" })
// @ts-expect-error package paths keep required settings.
Azure.model("deployment", { apiKey: "key" })

// `Settings` is derived from the provider function, so nothing is declared twice.
type GroqSettings = Assert<Equal<Groq.Settings, Provider.SettingsOf<typeof Groq.groq>>>
type GroqOptions = Assert<Equal<Groq.Settings["includeReasoning"], boolean | undefined>>
type BedrockOwn = Assert<Equal<AmazonBedrock.Settings["region"], string | undefined>>
// Naming an API swaps in its options: Mantle Messages has Messages' `effort` but not Converse's `guardrail`.
type MantleMessages = Assert<
  Equal<"guardrail" extends keyof AmazonBedrock.MantleMessagesSettings ? true : false, false>
>
type MantleEffort = Assert<Equal<"effort" extends keyof AmazonBedrock.MantleMessagesSettings ? true : false, true>>
type MantleOwn = Assert<Equal<AmazonBedrock.MantleMessagesSettings["profile"], string | undefined>>

void (true satisfies GroqSettings)
void (true satisfies GroqOptions)
void (true satisfies BedrockOwn)
void (true satisfies MantleMessages)
void (true satisfies MantleEffort)
void (true satisfies MantleOwn)

// Every provider module exports `Settings` derived from its provider function.
type AllProviderSettings = [
  Assert<Equal<Alibaba.Settings, Provider.SettingsOf<typeof Alibaba.alibaba>>>,
  Assert<Equal<AmazonBedrock.Settings, Provider.SettingsOf<typeof AmazonBedrock.amazonBedrock>>>,
  Assert<Equal<Anthropic.Settings, Provider.SettingsOf<typeof Anthropic.anthropic>>>,
  Assert<Equal<AnthropicCompatible.Settings, Provider.SettingsOf<typeof AnthropicCompatible.anthropicCompatible>>>,
  Assert<Equal<AssemblyAI.Settings, Provider.SettingsOf<typeof AssemblyAI.assemblyai>>>,
  Assert<Equal<Azure.Settings, Provider.SettingsOf<typeof Azure.azure>>>,
  Assert<Equal<Baseten.Settings, Provider.SettingsOf<typeof Baseten.baseten>>>,
  Assert<Equal<BytePlus.Settings, Provider.SettingsOf<typeof BytePlus.byteplus>>>,
  Assert<Equal<Cartesia.Settings, Provider.SettingsOf<typeof Cartesia.cartesia>>>,
  Assert<Equal<Cerebras.Settings, Provider.SettingsOf<typeof Cerebras.cerebras>>>,
  Assert<Equal<CloudflareAIGateway.Settings, Provider.SettingsOf<typeof CloudflareAIGateway.cloudflareAIGateway>>>,
  Assert<Equal<CloudflareWorkersAI.Settings, Provider.SettingsOf<typeof CloudflareWorkersAI.cloudflareWorkersAI>>>,
  Assert<Equal<Cohere.Settings, Provider.SettingsOf<typeof Cohere.cohere>>>,
  Assert<Equal<Deepgram.Settings, Provider.SettingsOf<typeof Deepgram.deepgram>>>,
  Assert<Equal<DeepInfra.Settings, Provider.SettingsOf<typeof DeepInfra.deepinfra>>>,
  Assert<Equal<DeepSeek.Settings, Provider.SettingsOf<typeof DeepSeek.deepseek>>>,
  Assert<Equal<DigitalOcean.Settings, Provider.SettingsOf<typeof DigitalOcean.digitalocean>>>,
  Assert<Equal<ElevenLabs.Settings, Provider.SettingsOf<typeof ElevenLabs.elevenlabs>>>,
  Assert<Equal<Fireworks.Settings, Provider.SettingsOf<typeof Fireworks.fireworks>>>,
  Assert<Equal<Google.Settings, Provider.SettingsOf<typeof Google.google>>>,
  Assert<Equal<GoogleVertex.Settings, Provider.SettingsOf<typeof GoogleVertex.googleVertex>>>,
  Assert<Equal<Groq.Settings, Provider.SettingsOf<typeof Groq.groq>>>,
  Assert<Equal<Meta.Settings, Provider.SettingsOf<typeof Meta.meta>>>,
  Assert<Equal<MiniMax.Settings, Provider.SettingsOf<typeof MiniMax.minimax>>>,
  Assert<Equal<Mistral.Settings, Provider.SettingsOf<typeof Mistral.mistral>>>,
  Assert<Equal<Moonshot.Settings, Provider.SettingsOf<typeof Moonshot.moonshot>>>,
  Assert<Equal<OpenAI.Settings, Provider.SettingsOf<typeof OpenAI.openai>>>,
  Assert<Equal<OpenAICompatible.Settings, Provider.SettingsOf<typeof OpenAICompatible.openaiCompatible>>>,
  Assert<Equal<OpenCode.Settings, Provider.SettingsOf<typeof OpenCode.opencode>>>,
  Assert<Equal<OpenRouter.Settings, Provider.SettingsOf<typeof OpenRouter.openrouter>>>,
  Assert<Equal<TogetherAI.Settings, Provider.SettingsOf<typeof TogetherAI.togetherai>>>,
  Assert<Equal<TypeSafeAI.Settings, Provider.SettingsOf<typeof TypeSafeAI.typesafeAI>>>,
  Assert<Equal<Venice.Settings, Provider.SettingsOf<typeof Venice.venice>>>,
  Assert<Equal<VercelAIGateway.Settings, Provider.SettingsOf<typeof VercelAIGateway.vercelAIGateway>>>,
  Assert<Equal<Volcengine.Settings, Provider.SettingsOf<typeof Volcengine.volcengine>>>,
  Assert<Equal<XAI.Settings, Provider.SettingsOf<typeof XAI.xai>>>,
  Assert<Equal<ZAI.Settings, Provider.SettingsOf<typeof ZAI.zai>>>,
  Assert<Equal<ZAICodingPlan.Settings, Provider.SettingsOf<typeof ZAICodingPlan.zaiCodingPlan>>>,
]

void (undefined as unknown as AllProviderSettings)
