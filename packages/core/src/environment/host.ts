export * as EnvironmentHost from "./host.js"

import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer, PlatformError } from "effect"
import { ChildProcessSpawner, make } from "effect/process/ChildProcessSpawner"

export interface Interface {
  /** True when the server host itself has a local execution plane (OS process spawning and host filesystem). */
  readonly available: boolean
}

export class Service extends Context.Service<Service, Interface>()("@opencode/EnvironmentHost") {}

export const unavailableSpawner = make(() =>
  Effect.fail(
    PlatformError.systemError({
      _tag: "Unknown",
      module: "Environment",
      method: "spawn",
      description: "This location has no execution plane: no workspace is attached and the host cannot spawn processes",
    }),
  ),
)

export const unavailableSpawnerLayer = Layer.succeed(ChildProcessSpawner, unavailableSpawner)

/** Explicit layer for hosts without a local execution plane (such as Cloudflare workerd). */
export const unavailableLayer = Layer.succeed(Service, Service.of({ available: false }))

export const node = makeGlobalNode({
  service: Service,
  layer: Layer.succeed(Service, Service.of({ available: true })),
  deps: [],
})
