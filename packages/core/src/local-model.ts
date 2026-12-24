export * as LocalModel from "./local-model.js"

import { LocalModel } from "@opencode/schema/local-model"
import type { Provider } from "@opencode/schema/provider"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer, Schema, type Scope, type Stream } from "effect"

export const Result = LocalModel.Result
export type Result = LocalModel.Result
export const Variant = LocalModel.Variant
export type Variant = LocalModel.Variant
export const PullEvent = LocalModel.PullEvent
export type PullEvent = LocalModel.PullEvent

export class RequestError extends Schema.TaggedError<RequestError>()("LocalModel.RequestError", {
  message: Schema.String,
}) {}

/** What a local provider plugin offers for the runtime it discovers. */
export interface Runtime {
  readonly providerID: Provider.ID
  readonly name: string
  readonly cancel: LocalModel.Runtime["cancel"]
  readonly available: () => boolean
  readonly pull: (model: string) => Stream.Stream<PullEvent>
  readonly search?: {
    /** An empty query lists popular repositories. */
    readonly query: (query: string) => Effect.Effect<readonly Result[], RequestError>
    readonly variants: (name: string) => Effect.Effect<readonly Variant[], RequestError>
  }
}

export interface Interface {
  /** Offers `runtime` until the scope closes. */
  readonly register: (runtime: Runtime) => Effect.Effect<void, never, Scope.Scope>
  readonly list: () => Effect.Effect<readonly LocalModel.Runtime[]>
  readonly get: (providerID: Provider.ID) => Effect.Effect<Runtime | undefined>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/LocalModel") {}

const layer = Layer.effect(
  Service,
  Effect.sync(() => {
    const runtimes = new Map<Provider.ID, Runtime>()
    return Service.of({
      register: (runtime) =>
        Effect.acquireRelease(
          Effect.sync(() => {
            runtimes.set(runtime.providerID, runtime)
          }),
          () =>
            Effect.sync(() => {
              if (runtimes.get(runtime.providerID) === runtime) runtimes.delete(runtime.providerID)
            }),
        ),
      list: () =>
        Effect.sync(() =>
          Array.from(runtimes.values(), (runtime) => ({
            providerID: runtime.providerID,
            name: runtime.name,
            available: runtime.available(),
            search: runtime.search !== undefined,
            cancel: runtime.cancel,
          })).toSorted((a, b) => a.name.localeCompare(b.name)),
        ),
      get: (providerID) => Effect.sync(() => runtimes.get(providerID)),
    })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [] })
