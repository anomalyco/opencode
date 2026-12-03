export * as PluginBackground from "./background.js"

import type { SessionSchema } from "../session/schema.js"
import { Context, Effect, Layer, Scope, SynchronizedRef } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"

/** An active task as the idle hook and the registry report it. Terminal tasks are not listed. */
export type Info = {
  readonly id: string
  readonly sessionID: SessionSchema.ID
  readonly description: string
}

/** A plugin's handle to one active task. Settling is idempotent and removes it from the active list. */
export interface Task {
  readonly id: string
  readonly complete: Effect.Effect<void>
  readonly fail: (error?: unknown) => Effect.Effect<void>
  readonly cancel: Effect.Effect<void>
}

export type RegisterInput = {
  readonly pluginID: string
  readonly sessionID: SessionSchema.ID
  readonly description: string
  /** Unique per plugin. Reusing an active id fails instead of replacing the running task. */
  readonly id?: string
}

export interface Interface {
  /** Every active task in this Location, regardless of Session or plugin. */
  readonly active: Effect.Effect<readonly Info[]>
  /**
   * Registers a task under the plugin scope this effect runs in. The task is removed when that
   * scope closes, so a plugin unload does not leave orphaned work behind. The registry is
   * process-local: a server restart drops it.
   */
  readonly register: (input: RegisterInput) => Effect.Effect<Task, Error, Scope.Scope>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/PluginBackground") {}

type Entry = {
  readonly info: Info
  readonly token: object
}

export const make = Effect.gen(function* () {
  const entries = yield* SynchronizedRef.make(new Map<string, Entry>())

  const active: Interface["active"] = SynchronizedRef.get(entries).pipe(
    Effect.map((current) => Array.from(current.values(), (entry) => entry.info)),
  )

  // A token, rather than the task id, identifies one registration: a stale handle can never
  // remove a later task that reused its id.
  const settle = (token: object) =>
    SynchronizedRef.update(entries, (current) => {
      const next = new Map(current)
      for (const [key, entry] of current) if (entry.token === token) next.delete(key)
      return next
    })

  const register: Interface["register"] = Effect.fn("PluginBackground.register")(function* (input) {
    const scope = yield* Scope.Scope
    const token = {}
    const id = input.id ?? crypto.randomUUID()
    const key = `${input.pluginID}\u0000${id}`
    const info: Info = { id, sessionID: input.sessionID, description: input.description }
    yield* SynchronizedRef.modifyEffect(entries, (current) =>
      current.has(key)
        ? Effect.fail(new Error(`Background task "${id}" is already registered by this plugin`))
        : Effect.succeed([undefined, new Map(current).set(key, { info, token })] as const),
    )
    yield* Scope.addFinalizer(scope, settle(token))
    return { id, complete: settle(token), fail: () => settle(token), cancel: settle(token) }
  })

  return Service.of({ active, register })
})

export const layer = Layer.effect(Service, make)

export const node = makeLocationNode({ service: Service, layer, deps: [] })
