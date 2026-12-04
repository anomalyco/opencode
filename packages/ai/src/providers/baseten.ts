import { Effect } from "effect"
import { Api } from "../api.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { SystemOne } from "../protocols/system-one.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { DecisionRoute } from "../route/decision.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"

export interface BasetenDecisionOptions {
  readonly [key: string]: unknown
  readonly max_len?: number
}

export type Settings = ProviderPackage.Settings &
  OpenAIProviderOptionsInput & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

// Baseten reads media only as parts in a user message inside `state.messages`, not in any of the System One
// placements models.dev describes, so its decision protocol fixes that placement.
const decisionProtocol = DecisionRoute.protocol({
  ...SystemOne.protocol,
  id: "baseten-system-one",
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
    language: OpenAIChat.api.with<OpenAIProviderOptionsInput>({}),
    decision: Api.http({
      name: "baseten-system-one",
      kind: "decision",
      protocol: decisionProtocol,
      path: "/systemone",
    }).with<BasetenDecisionOptions>({}),
  },
})

export const model: ProviderPackage.Model<Settings, OpenAIProviderOptionsInput> = Provider.entrypoint(baseten)

export * as Baseten from "./baseten.js"
