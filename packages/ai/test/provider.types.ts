import { Schema } from "effect"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { Provider } from "../src/provider.js"
import { DeepSeek } from "../src/providers/deepseek.js"

const ChatV2 = { ...OpenAIChat.api, name: "chat-v2" as const }

const provider = Provider.make({
  id: "example",
  baseURL: "https://example.test",
  auth: Provider.apiKey("EXAMPLE_API_KEY"),
  settings: Schema.Struct({ region: Schema.String }),
  apis: { language: [OpenAIChat.api, ChatV2] },
})

provider.model("m")
provider.model("m", { api: "chat-v2" })
// @ts-expect-error the pinned API must be one the provider lists
provider.model("m", { api: "responses" })

Provider.bind(provider.model("m"), "language")
// @ts-expect-error the provider serves no image API
Provider.bind(provider.model("m"), "image")

Provider.entrypoint(provider, { kind: "language", api: "chat-v2" })
// @ts-expect-error the provider serves no image API
Provider.entrypoint(provider, { kind: "image" })

provider.with({ apiKey: "key", baseURL: "https://proxy.test", headers: { a: "1" }, region: "eu" })
// @ts-expect-error settings are typed by the provider's schema
provider.with({ region: 1 })
// @ts-expect-error unknown settings are rejected
provider.with({ project: "p" })
// @ts-expect-error DeepSeek has no provider settings
DeepSeek.deepseek.with({ region: "eu" })

Provider.make({
  id: "twice",
  auth: Provider.keyless,
  // @ts-expect-error an API name may appear once per kind
  apis: { language: [OpenAIChat.api, { api: OpenAIChat.api, baseURL: "https://other.test" }] },
})

Provider.make({
  id: "bare",
  auth: Provider.keyless,
  apis: { language: OpenAIChat.api },
})

DeepSeek.model("deepseek-chat")
DeepSeek.model("deepseek-chat", { apiKey: "key", reasoningEffort: "high" })
