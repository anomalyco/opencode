import { Effect } from "effect"
import { Api } from "../api.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { SystemOne } from "../protocols/system-one.js"
import { Provider } from "../provider.js"
import { DecisionRoute } from "../route/decision.js"
import type { OpenAINativeOptionsInput } from "./openai-options.js"
import { optionKeys } from "../schema/index.js"

export interface BasetenDecisionOptions {
  readonly [key: string]: unknown
  readonly max_len?: number
}

// Baseten reads media only as parts in a user message inside `state.messages`, not in any of the System One
// placements models.dev describes, so its decision protocol fixes that placement.
const decisionProtocol = DecisionRoute.protocol({
  ...SystemOne.protocol,
  id: "baseten-system-one",
  nativeKeys: optionKeys<BasetenDecisionOptions>()("max_len"),
  body: {
    from: (request) =>
      SystemOne.encodeBody(request, "state.messages").pipe(
        Effect.map((body) => ({ ...body, model: request.model.id })),
      ),
  },
})

export const baseten = Provider.make({
  id: "baseten",
  baseURL: "https://inference.baseten.co/v1",
  auth: Provider.apiKey("BASETEN_API_KEY"),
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
