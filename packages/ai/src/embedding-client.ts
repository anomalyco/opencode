import { internal } from "./api-internal.js"
import { Effect } from "effect"
import { EmbeddingResponse, type EmbeddingOptions, type EmbeddingRequest } from "./embedding.js"
import { addUsage } from "./loop.js"
import { inlineRouteOf } from "./media-model.js"
import type { Model } from "./model.js"
import { Api } from "./api.js"
import { retryEffect, type RetryOptions } from "./retry.js"
import type { RequestExecutor } from "./route/executor.js"
import { AIError, type Usage } from "./schema/index.js"

export type Execute = RequestExecutor.Interface["execute"]

export interface Interface {
  readonly generate: <Options extends EmbeddingOptions>(
    request: EmbeddingRequest<Model<"embedding", Options>>,
    options?: { readonly retry?: boolean | RetryOptions },
  ) => Effect.Effect<EmbeddingResponse, AIError>
}

export const make = (execute: Execute): Interface => ({
  generate: Effect.fnUntraced(function* (request, options) {
    const api = internal(request.model.api)
    const route = inlineRouteOf<EmbeddingRequest, EmbeddingResponse>(request.model, api, request.apiKey)
    const response = yield* split(Api.maxValues(api.maxValues, request.model.id), (part) =>
      retryEffect(route.generate(part, execute), options?.retry),
    )(request)
    if (response.embeddings.length === request.values.length) return response
    return yield* new AIError({
      reason: new AIError.InvalidOutput({
        route: route.id,
        message: `Expected ${request.values.length} embeddings, got ${response.embeddings.length}`,
      }),
    })
  }),
})

const CONCURRENCY = 4

/**
 * Splits a request whose values exceed `maxValues` (the most one HTTP request may carry) into requests of that size,
 * sent a few at a time, and joins the parts: vectors in value order, usage summed when every part reports it, and each
 * part's metadata in order under `native[key].responses`.
 */
const split =
  (maxValues: number | undefined, generate: Generate): Generate =>
  (request) => {
    if (maxValues === undefined || request.values.length <= maxValues) return generate(request)
    const chunks = Array.from({ length: Math.ceil(request.values.length / maxValues) }, (_, index) =>
      request.values.slice(index * maxValues, (index + 1) * maxValues),
    )
    return Effect.forEach(chunks, (values) => generate({ ...request, values }), {
      concurrency: CONCURRENCY,
    }).pipe(
      Effect.map((responses) => {
        const keys = [...new Set(responses.flatMap((response) => Object.keys(response.native ?? {})))]
        return new EmbeddingResponse({
          embeddings: responses.flatMap((response) => response.embeddings),
          usage: responses.every((response) => response.usage !== undefined)
            ? responses.reduce<Usage | undefined>((total, response) => addUsage(total, response.usage), undefined)
            : undefined,
          native:
            keys.length === 0
              ? undefined
              : Object.fromEntries(
                  keys.map((key) => [key, { responses: responses.map((response) => response.native?.[key] ?? {}) }]),
                ),
        })
      }),
    )
  }

type Generate = (request: EmbeddingRequest) => Effect.Effect<EmbeddingResponse, AIError>

export * as EmbeddingClient from "./embedding-client.js"
