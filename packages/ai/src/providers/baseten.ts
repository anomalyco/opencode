import { Effect } from "effect"
import { Api } from "../api.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { SystemOne } from "../protocols/system-one.js"
import { Provider } from "../provider.js"
import catalog from "./catalog/baseten.json" with { type: "json" }
import type { OpenAINativeOptionsInput } from "./openai-options.js"

export interface BasetenDecisionOptions {
  readonly [key: string]: unknown
  readonly max_len?: number
}

// Baseten reads media only as parts in a user message inside `state.messages`, not in any of the System One
// placements models.dev describes, so its decision protocol fixes that placement.
const decisionProtocol: Api.Decision["protocol"] = {
  ...SystemOne.protocol,
  id: "baseten-system-one",
  body: {
    from: (request) =>
      SystemOne.encodeBody(request, "state.messages").pipe(
        Effect.map((body) => MediaProtocol.json({ ...body, model: request.model.id })),
      ),
  },
}

export const baseten = Provider.make({
  id: "baseten",
  baseURL: "https://inference.baseten.co/v1",
  auth: Provider.apiKey("BASETEN_API_KEY"),
  catalog,
  apis: {
    language: OpenAIChat.api.with<OpenAINativeOptionsInput>({}),
    decision: Api.http({
      name: "baseten-system-one",
      kind: "decision",
      protocol: decisionProtocol,
      path: "/systemone",
    }).with<BasetenDecisionOptions>({}),
  },
})

export type Settings = Provider.SettingsOf<typeof baseten>

export const model = Provider.entrypoint(baseten)

export * as Baseten from "./baseten.js"
