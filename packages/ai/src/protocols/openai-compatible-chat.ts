import { Api } from "../api.js"
import { Route } from "../route/client.js"
import { Endpoint } from "../route/endpoint.js"
import * as OpenAIChat from "./openai-chat.js"

const ADAPTER = "openai-compatible-chat"

/**
 * Route for non-OpenAI providers that expose an OpenAI Chat-compatible
 * `/chat/completions` endpoint. Reuses `OpenAIChat.protocol` end-to-end and
 * overrides only the route id so providers can be resolved per-family without
 * colliding with native OpenAI. Provider helpers configure the route endpoint
 * before model selection.
 */
export const route = Route.make({
  id: ADAPTER,
  providerMetadataKey: "openai",
  protocol: OpenAIChat.protocol,
  endpoint: Endpoint.path("/chat/completions"),
  framing: OpenAIChat.framing,
})

/** Chat Completions as non-OpenAI hosts serve it; each host binds its own base URL, auth and diagnostic id. */
export const api = Api.http({
  name: "chat-completions",
  kind: "language",
  protocol: OpenAIChat.protocol,
  path: OpenAIChat.PATH,
  framing: OpenAIChat.framing,
})

export * as OpenAICompatibleChat from "./openai-compatible-chat.js"
