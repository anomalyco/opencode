import { Api } from "../api.js"
import { OpenResponses } from "./open-responses.js"

/** Open Responses as servers other than OpenAI expose it at `/responses`. */
export const api = Api.http({
  name: "responses",
  kind: "language",
  protocol: OpenResponses.protocol,
  path: OpenResponses.PATH,
  transport: OpenResponses.httpTransport,
})

export * as OpenAICompatibleResponses from "./openai-compatible-responses.js"
