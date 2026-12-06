import type { Effect } from "effect"
import type { HttpClientResponse } from "effect/http"
import type { EmbeddingRequest, EmbeddingResponse } from "../embedding.js"
import type { AIError } from "../schema/index.js"

/** One embedding API: how a request becomes its JSON body and how its response becomes an `EmbeddingResponse`. */
export interface Protocol {
  readonly id: string
  readonly name: string
  /** The `native` keys `body.from` maps; `UnknownOptions` decides what happens to the rest. Unset reads `native` itself. */
  readonly nativeKeys?: ReadonlyArray<string>
  readonly body: { readonly from: (request: EmbeddingRequest) => Effect.Effect<Record<string, unknown>, AIError> }
  readonly response: {
    readonly decode: (
      response: HttpClientResponse.HttpClientResponse,
      context: { readonly request: EmbeddingRequest; readonly metadataKey: string },
    ) => Effect.Effect<EmbeddingResponse, AIError>
  }
}

export const protocol = (input: Protocol) => input

export * as EmbeddingRoute from "./embedding.js"
