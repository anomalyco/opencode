import type { Effect } from "effect"
import type { HttpClientResponse } from "effect/http"
import type { DecisionRequest, DecisionResponse } from "../decision.js"
import type { AIError } from "../schema/index.js"

/** One decision API: how a request becomes its JSON body and how its response becomes a `DecisionResponse`. */
export interface Protocol {
  readonly id: string
  readonly name: string
  /** The `native` keys `body.from` maps; `UnknownOptions` decides what happens to the rest. Unset reads `native` itself. */
  readonly nativeKeys?: ReadonlyArray<string>
  /** The host only takes inline data, so URL media is downloaded before `body.from`. */
  readonly inlineMedia?: boolean
  readonly body: { readonly from: (request: DecisionRequest) => Effect.Effect<Record<string, unknown>, AIError> }
  readonly response: {
    readonly decode: (
      response: HttpClientResponse.HttpClientResponse,
      context: { readonly request: DecisionRequest; readonly metadataKey: string },
    ) => Effect.Effect<DecisionResponse, AIError>
  }
}

export const protocol = (input: Protocol) => input

export * as DecisionRoute from "./decision.js"
