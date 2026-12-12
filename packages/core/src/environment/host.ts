export * as EnvironmentHost from "./host.js"

import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer } from "effect"
import { ChildProcessSpawner } from "effect/process/ChildProcessSpawner"
import { EnvironmentUnavailable } from "./unavailable.js"

export interface Interface {
  /** True when the server host itself has a local execution plane (OS process spawning and host filesystem). */
  readonly available: boolean
}

export class Service extends Context.Service<Service, Interface>()("@opencode/EnvironmentHost") {}

/** Explicit layer for hosts without a local execution plane (such as Cloudflare workerd). */
export const unavailableLayer = Layer.succeed(Service, Service.of({ available: false }))

const layer = Layer.effect(
  Service,
  Effect.map(ChildProcessSpawner, (spawner) =>
    // Fallback for callers that only replace CrossSpawnSpawner with EnvironmentUnavailable.layer.
    Service.of({ available: spawner !== EnvironmentUnavailable.spawner }),
  ),
)

export const node = makeGlobalNode({
  service: Service,
  layer,
  deps: [CrossSpawnSpawner.node],
})
