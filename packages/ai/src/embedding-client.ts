import { Effect } from "effect"
import type { EmbeddingModel, EmbeddingOptions, EmbeddingRequest, EmbeddingResponse } from "./embedding.js"
import type { RequestExecutor } from "./route/executor.js"
import { AIError, InvalidProviderOutputError } from "./schema/index.js"
import { ModelHost } from "./model-host.js"

export type Execute = RequestExecutor.Interface["execute"]

export interface Interface {
  readonly generate: <Options extends EmbeddingOptions>(
    request: EmbeddingRequest<EmbeddingModel<Options>>,
  ) => Effect.Effect<EmbeddingResponse, AIError>
}

export const make = (execute: Execute): Interface => ({
  generate: Effect.fnUntraced(function* (request) {
    const route = request.model.route
    const response = yield* route.generate(request, execute)
    if (response.embeddings.length === request.values.length) return response
    return yield* new AIError({
      reason: new InvalidProviderOutputError({
        route: ModelHost.diagnosticID(request.model),
        message: `Expected ${request.values.length} embeddings, got ${response.embeddings.length}`,
      }),
    })
  }),
})

export * as EmbeddingClient from "./embedding-client.js"
