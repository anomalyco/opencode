export * as ModelBatch from "./model-batch.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Effect, type JsonSchema, Layer, Ref, Schema, type Scope } from "effect"

/**
 * Provider batch APIs, which run many single-turn model calls at once at the provider's batch price and answer them
 * within hours. Each provider plugin that can batch registers a backend for its provider; Code Mode's `llm.batch()`
 * sends to it.
 */

/** One single-turn call: a prompt, an optional system prompt, and the JSON Schema its answer must match. */
export interface Request {
  readonly customID: string
  readonly prompt: string
  readonly system?: string
  readonly schema?: JsonSchema.JsonSchema
  /** The most tokens the answer may use, reasoning included where the provider counts it. */
  readonly maxOutputTokens: number
}

/** A request's answer: its text, or why the provider gave none. */
export type Outcome =
  | { readonly customID: string; readonly text: string }
  | { readonly customID: string; readonly error: string }

export interface Status {
  /** Whether the batch ended and its results can be read. */
  readonly ended: boolean
}

/**
 * A refused or failed batch call. `limit` marks a usage, quota or rate limit that refuses another batch; `retryable` a
 * failure that may not happen again, such as the provider being unreachable, its 5xx or a 429 while reading a batch.
 */
export class BatchError extends Schema.TaggedError<BatchError>()("ModelBatch.BatchError", {
  message: Schema.String,
  limit: Schema.Boolean,
  retryable: Schema.optional(Schema.Boolean),
}) {}

export interface Backend {
  /** The most requests one batch takes. */
  readonly maxRequests: number
  readonly submit: (input: {
    readonly model: string
    readonly requests: ReadonlyArray<Request>
  }) => Effect.Effect<{ readonly id: string }, BatchError>
  readonly status: (id: string) => Effect.Effect<Status, BatchError>
  /** Every request's outcome once the batch ended, each request once. */
  readonly results: (id: string) => Effect.Effect<ReadonlyArray<Outcome>, BatchError>
  readonly cancel: (id: string) => Effect.Effect<void, BatchError>
}

export interface Interface {
  /** Installs `backend` for `providerID` until the scope closes. */
  readonly register: (providerID: string, backend: Backend) => Effect.Effect<void, never, Scope.Scope>
  readonly get: (providerID: string) => Effect.Effect<Backend | undefined>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ModelBatch") {}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const backends = yield* Ref.make(new Map<string, Backend>())
    return Service.of({
      register: (providerID, backend) =>
        Effect.acquireRelease(
          Ref.update(backends, (current) => new Map(current).set(providerID, backend)),
          () =>
            Ref.update(backends, (current) => {
              if (current.get(providerID) !== backend) return current
              const next = new Map(current)
              next.delete(providerID)
              return next
            }),
        ).pipe(Effect.asVoid),
      get: (providerID) => Ref.get(backends).pipe(Effect.map((current) => current.get(providerID))),
    })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [] })
