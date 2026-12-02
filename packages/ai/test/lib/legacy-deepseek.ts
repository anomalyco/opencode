import { OpenAIChat } from "../../src/protocols/openai-chat.js"
import { bearerRouteDefaults, toConfig } from "../../src/providers/settings.js"
import type { Settings } from "../../src/providers/deepseek.js"
import { Route } from "../../src/route/client.js"
import { Endpoint } from "../../src/route/endpoint.js"

const baseURL = "https://api.deepseek.com/v1"

const route = Route.make({
  id: "deepseek-chat",
  provider: "deepseek",
  providerMetadataKey: "deepseek",
  protocol: OpenAIChat.protocol,
  endpoint: Endpoint.path("/chat/completions", { baseURL }),
  framing: OpenAIChat.framing,
})

/** DeepSeek's package path as it was before it moved onto `Provider.make`, to check the port sends the same requests. */
export const legacyDeepSeek = (modelID: string, settings?: Settings) =>
  route
    .with(bearerRouteDefaults(toConfig(settings), "DEEPSEEK_API_KEY", baseURL))
    .model({ id: modelID, compatibility: { maxTokensField: "max_tokens" } })
