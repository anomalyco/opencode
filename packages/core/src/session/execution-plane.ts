export * as ExecutionPlane from "./execution-plane.js"

import { Context, Effect, Layer } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import type { SessionStore } from "./store.js"

/** Identity and liveness policy shared by admission, recovery, and goal reconciliation. */
export type Interface = SessionStore.Owner

export class Service extends Context.Service<Service, Interface>()("@opencode/ExecutionPlane") {}

let fallbackOwner: Interface | undefined
/** One identity per process when an embedder does not explicitly configure a plane. */
export function fallback() {
  return (fallbackOwner ??= {
    id: crypto.randomUUID(),
    generation: 1,
    managed: false,
    heartbeatTtlMs: 30_000,
  })
}

export const layer = Layer.effect(Service, Effect.sync(fallback))

export function configured(owner: Interface) {
  return makeGlobalNode({ service: Service, layer: Layer.succeed(Service, owner), deps: [] })
}

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
