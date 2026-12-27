export * as Environments from "./environments.js"

import type { Availability } from "@opencode/schema/environment"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer } from "effect"
import { ChildProcessSpawner } from "effect/process/ChildProcessSpawner"
import { EnvironmentHost } from "./environment/host.js"
import { Environment } from "./environment/index.js"
import { Machines } from "./machine/machines.js"
import { Workspace } from "./workspace.js"

export interface Interface {
  /**
   * Total lookup for any environment ID: local, a paired machine, or a workspace sandbox.
   * Returns a failing handle when a machine was removed instead of falling back to the host.
   * Never boots a Location and never holds a workspace lease longer than one operation.
   */
  readonly get: (id: Environment.ID) => Effect.Effect<Environment.Interface>
  /**
   * Strict lookup for an environment ID typed by a user or model.
   * Fails immediately with NotFound when a machine or workspace does not exist, without waking lazy sandboxes.
   */
  readonly lookup: (id: Environment.ID) => Effect.Effect<Environment.Interface, Machines.NotFound | Workspace.NotFound>
  /** Whether an environment prefix is known (local, a registered workspace, or a registered paired machine). */
  readonly has: (id: Environment.ID) => Effect.Effect<boolean>
  /** Whether an environment can take work right now, asked without waking a cold sandbox. */
  readonly availability: (id: Environment.ID) => Effect.Effect<Availability>
}

export type { Availability }

const ready: Availability = { _tag: "Ready" }
const cold: Availability = { _tag: "Cold" }

export class Service extends Context.Service<Service, Interface>()("@opencode/Environments") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const host = yield* EnvironmentHost.Service
    const spawner = yield* ChildProcessSpawner
    const machines = yield* Machines.Service
    const workspaces = yield* Workspace.Service
    const local = host.available ? Environment.local(spawner) : Environment.bare(spawner)

    const classify = (id: Environment.ID) => {
      if (id === Environment.localID) return { type: "local" as const }
      if (Workspace.isID(id)) return { type: "workspace" as const, id }
      return { type: "machine" as const }
    }

    // Workspace.connect builds a lazy per-operation driver without waking or provisioning here.
    const sandbox = (id: Workspace.ID) =>
      Effect.map(workspaces.connect(id), (driver) => Environment.workspace(id, driver))

    return Service.of({
      get: Effect.fn("Environments.get")(function* (id: Environment.ID) {
        const target = classify(id)
        if (target.type === "local") return local
        if (target.type === "workspace") return yield* sandbox(target.id)
        return yield* machines
          .get(id)
          .pipe(Effect.catchTag("Machines.NotFound", (error) => Effect.succeed(Environment.unavailable(id, error))))
      }),
      lookup: Effect.fn("Environments.lookup")(function* (id: Environment.ID) {
        const target = classify(id)
        if (target.type === "local") return local
        if (target.type === "workspace") {
          if (!(yield* workspaces.exists(target.id))) return yield* new Workspace.NotFound({ workspaceID: target.id })
          return yield* sandbox(target.id)
        }
        return yield* machines.get(id)
      }),
      has: Effect.fn("Environments.has")(function* (id: Environment.ID) {
        const target = classify(id)
        if (target.type === "local") return true
        if (target.type === "workspace") return yield* workspaces.exists(target.id)
        return yield* machines.get(id).pipe(
          Effect.as(true),
          Effect.catchTag("Machines.NotFound", () => Effect.succeed(false)),
        )
      }),
      availability: Effect.fn("Environments.availability")(function* (id: Environment.ID) {
        const target = classify(id)
        if (target.type === "local") return ready
        if (target.type === "workspace") {
          if (yield* workspaces.connected(target.id)) return ready
          if (yield* workspaces.exists(target.id)) return cold
          return { _tag: "Unavailable", error: new Workspace.NotFound({ workspaceID: target.id }) }
        }
        return yield* machines.ready(id).pipe(
          Effect.as(ready),
          Effect.catch((error) => Effect.succeed<Availability>({ _tag: "Unavailable", error })),
        )
      }),
    })
  }),
)

export const node = makeGlobalNode({
  service: Service,
  layer,
  deps: [EnvironmentHost.node, CrossSpawnSpawner.node, Machines.node, Workspace.node],
})
