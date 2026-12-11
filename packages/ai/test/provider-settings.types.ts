import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { Provider } from "../src/provider.js"
import { AmazonBedrock } from "../src/providers/amazon-bedrock.js"
import { Anthropic } from "../src/providers/anthropic.js"
import { AnthropicCompatible } from "../src/providers/anthropic-compatible.js"
import { Azure } from "../src/providers/azure.js"
import { GoogleVertex } from "../src/providers/google-vertex.js"
import { model as googleVertexMessages } from "../src/providers/google-vertex/messages.js"
import { Groq } from "../src/providers/groq.js"
import { OpenAI } from "../src/providers/openai.js"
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
