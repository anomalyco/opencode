import { Api } from "../api.js"
import { Route } from "../route/client.js"
import { Endpoint } from "../route/endpoint.js"
import { OpenResponses } from "./open-responses.js"

const ADAPTER = "openai-compatible-responses"

/**
 * Deployment adapter for providers that expose an Open Responses-compatible
 * `/responses` endpoint. Provider helpers configure identity, endpoint, and
 * auth while the semantic protocol remains provider-neutral.
 */
export const route = Route.make({
  id: ADAPTER,
  providerMetadataKey: "openresponses",
  protocol: OpenResponses.protocol,
  endpoint: Endpoint.path(OpenResponses.PATH),
  transport: OpenResponses.httpTransport,
  options: { providerOptions: { store: false, include: ["reasoning.encrypted_content"] } },
})

/** Open Responses as servers other than OpenAI expose it at `/responses`. */
export const api = Api.http({
  name: "responses",
  kind: "language",
  protocol: OpenResponses.protocol,
  path: OpenResponses.PATH,
  transport: OpenResponses.httpTransport,
})

export * as OpenAICompatibleResponses from "./openai-compatible-responses.js"
