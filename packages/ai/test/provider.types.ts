import { Config } from "effect"
import type { ImageModel } from "../src/image.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { Provider } from "../src/provider.js"
import * as Azure from "../src/providers/azure.js"
import * as OpenAI from "../src/providers/openai.js"
import type { LanguageModel } from "../src/schema/index.js"

const configApiKey = Config.Redacted("OPENAI_API_KEY")

const local = Provider.make({
  id: "local",
  baseURL: "http://localhost:8080/v1",
  auth: Provider.apiKey("LOCAL_API_KEY"),
  apis: { language: OpenAIChat.api },
})

const chat: LanguageModel = local().model("m")
local({ apiKey: "key" }).model("m", { api: "chat-completions" })
local({ apiKey: configApiKey, headers: { "x-source": "test" }, providerOptions: { temperature: 1 } }).model("m")
local({ apiKey: false }).model("m")

// @ts-expect-error the provider serves no API of that name.
local().model("m", { api: "responses" })

// @ts-expect-error apiKey only accepts string, Redacted<string>, Config<string | Redacted<string>>, or false.
local({ apiKey: true })

const image: ImageModel = OpenAI.openai().model("gpt-image-2", { api: "openai-images" })
OpenAI.openai({ organization: "org", queryParams: { a: "b" } }).model("gpt-5.4", { api: "chat-completions" })

OpenAI.model("gpt-5.4", { apiKey: "sk-test", reasoningEffort: "high" })
OpenAI.model("gpt-5.4", { apiKey: false, baseURL: "http://localhost:8080/v1" })

// @ts-expect-error apiKey only accepts a string or false.
OpenAI.model("gpt-5.4", { apiKey: 123 })

// @ts-expect-error Azure requires at least one of `resourceName` or `baseURL`.
Azure.model("deployment")
Azure.model("deployment", { apiKey: "azure-key", resourceName: "resource" })

export { chat, image }
